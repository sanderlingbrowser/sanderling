//! The instructions of a function as Cranelift's.
//!
//! A register of the interpreter is a 64-bit word; here it is a variable of that size, and what an instruction computes at
//! another type is converted on the way in and out, which Cranelift takes out again where the two meet. What is not
//! translated goes to the executor's callbacks (`WasmJitFunction`) with the registers in a file on the native stack.

use std::collections::HashMap;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32, F64, I8, I16, I32, I64};
use cranelift_codegen::ir::{self, AbiParam, Block, BlockArg, InstBuilder, JumpTableData, MemFlagsData, SigRef, Signature, StackSlot, StackSlotData, StackSlotKind, Type, Value};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use j8bytecode::{Constant, Insn, Op, WasmValType};
use j8executor::{WasmCtx, WasmJitFunction};

use crate::blocks::Blocks;

const UNREACHABLE: u64 = 0;
const DIVIDE_BY_ZERO: u64 = 1;
const OVERFLOW: u64 = 2;
const INVALID_CONVERSION: u64 = 3;
const NULL_REFERENCE: u64 = 9;

/// The most registers of a function: they take native stack.
const REGISTERS: usize = 4096;
/// The most words copied for instructions that the interpreter runs.
const COPIES: usize = 200_000;

/// How the code is entered: by a call, or by the interpreter in the middle of a loop.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Call,
    Osr,
}

/// The signature of an entry: the context, the words that go in and out, and the first parameter words once more.
pub fn entry(convention: CallConv) -> Signature {
    callback(convention, 2 + WasmCtx::PARAMS)
}

fn callback(convention: CallConv, parameters: usize) -> Signature {
    let mut s = Signature::new(convention);
    s.params = vec![AbiParam::new(I64); parameters];
    s.returns = vec![AbiParam::new(I64)];
    s
}

/// What a load or store in linear memory moves.
struct Access {
    bytes: u8,
    signed: bool,
    /// Whether the value is an `i64` or `f64`.
    wide: bool,
}

impl Access {
    /// And whether it is a store.
    fn of(op: Op) -> Option<(Self, bool)> {
        let (bytes, signed, wide, store) = match op {
            Op::I32Load | Op::F32Load => (4, false, false, false),
            Op::I64Load | Op::F64Load => (8, false, true, false),
            Op::I32Load8S => (1, true, false, false),
            Op::I32Load8U => (1, false, false, false),
            Op::I32Load16S => (2, true, false, false),
            Op::I32Load16U => (2, false, false, false),
            Op::I64Load8S => (1, true, true, false),
            Op::I64Load8U => (1, false, true, false),
            Op::I64Load16S => (2, true, true, false),
            Op::I64Load16U => (2, false, true, false),
            Op::I64Load32S => (4, true, true, false),
            Op::I64Load32U => (4, false, true, false),
            Op::I32Store | Op::F32Store | Op::I64Store32 => (4, false, false, true),
            Op::I64Store | Op::F64Store => (8, false, true, true),
            Op::I32Store8 | Op::I64Store8 => (1, false, false, true),
            Op::I32Store16 | Op::I64Store16 => (2, false, false, true),
            _ => return None,
        };
        Some((Self { bytes, signed, wide }, store))
    }

    fn ty(&self) -> Type {
        match self.bytes {
            1 => I8,
            2 => I16,
            4 => I32,
            _ => I64,
        }
    }
}

pub struct Translator<'a> {
    pub b: FunctionBuilder<'a>,
    pub f: &'a WasmJitFunction<'a>,
    blocks: &'a Blocks,
    target: TargetFrontendConfig,
    convention: CallConv,
    /// The block of each first instruction.
    at: HashMap<usize, Block>,
    registers: Vec<Variable>,
    base: Variable,
    len: Variable,
    ctx: Value,
    io: Value,
    /// The registers as the callbacks see them.
    file: StackSlot,
    /// The callbacks' signatures by the number of parameters.
    signatures: HashMap<usize, SigRef>,
    traps: HashMap<u64, Block>,
    exit: Option<Block>,
    /// How far behind an index the memory is known to go on, in the block at hand.
    within: HashMap<Value, u64>,
    /// The vectors that two registers' words are, in the block at hand.
    pub vectors: HashMap<(Value, Value), Value>,
    copied: usize,
}

impl<'a> Translator<'a> {
    pub fn new(func: &'a mut ir::Function, frontend: &'a mut FunctionBuilderContext, f: &'a WasmJitFunction<'a>, blocks: &'a Blocks, target: TargetFrontendConfig) -> Self {
        let convention = func.signature.call_conv;
        let mut b = FunctionBuilder::new(func, frontend);
        let count = f.registers.max(f.params).max(f.results).max(1);
        let size = count.saturating_mul(8);
        let file = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3));
        let registers = (0..count).map(|_| b.declare_var(I64)).collect();
        let (base, len) = (b.declare_var(I64), b.declare_var(I64));
        let first = b.create_block();
        b.append_block_params_for_function_params(first);
        b.switch_to_block(first);
        let (ctx, io) = (b.block_params(first)[0], b.block_params(first)[1]);
        let at = blocks.starts.iter().map(|&pc| (pc, b.create_block())).collect();
        Self { b, f, blocks, target, convention, at, registers, base, len, ctx, io, file, signatures: HashMap::new(), traps: HashMap::new(), exit: None, within: HashMap::new(), vectors: HashMap::new(), copied: 0 }
    }

    pub fn run(mut self, kind: Kind) -> Option<()> {
        if self.registers.len() > REGISTERS {
            return None;
        }
        self.reload();
        match kind {
            Kind::Call => {
                let first = self.b.current_block()?;
                for r in 0..usize::try_from(self.f.params).ok()? {
                    let v = if r < WasmCtx::PARAMS { self.b.block_params(first)[2 + r] } else { self.word(self.io, r)? };
                    self.put(r, v)?;
                }
                self.poll(Self::ENTRY);
                self.b.ins().jump(self.at[&0], &[]);
            }
            Kind::Osr => {
                for r in 0..usize::try_from(self.f.registers).ok()? {
                    let v = self.word(self.io, r)?;
                    self.put(r, v)?;
                }
                let resume = self.context(WasmCtx::OSR);
                for &header in self.blocks.loops.keys() {
                    let next = self.b.create_block();
                    let here = self.b.ins().icmp_imm(IntCC::Equal, resume, i64::try_from(header).ok()?);
                    self.b.ins().brif(here, self.at[&header], &[], next, &[]);
                    self.b.switch_to_block(next);
                }
                self.trap(WasmCtx::UNSUPPORTED);
            }
        }
        let mut open = false;
        for (pc, &w) in self.f.code.insns.iter().enumerate() {
            if let Some(&block) = self.at.get(&pc) {
                if open {
                    self.b.ins().jump(block, &[]);
                }
                self.b.switch_to_block(block);
                self.within.clear();
                self.vectors.clear();
                open = true;
                if let Some(&length) = self.blocks.loops.get(&pc) {
                    self.poll(i64::try_from(length).ok()?);
                }
            }
            if !open {
                return None;
            }
            open = self.instruction(pc, w)?;
        }
        if open {
            return None;
        }
        self.leave();
        self.b.seal_all_blocks();
        self.b.finalize(self.target);
        Some(())
    }

    /// The price of a call.
    const ENTRY: i64 = 8;

    // ---- values ----

    fn word_at(i: usize) -> Option<i32> {
        i32::try_from(i.checked_mul(8)?).ok()
    }

    fn constant(&mut self, bits: u64) -> Value {
        self.b.ins().iconst(I64, bits.cast_signed())
    }

    /// Word `i` behind `base`.
    fn word(&mut self, base: Value, i: usize) -> Option<Value> {
        Some(self.b.ins().load(I64, MemFlagsData::trusted(), base, Self::word_at(i)?))
    }

    fn context(&mut self, offset: i32) -> Value {
        self.b.ins().load(I64, MemFlagsData::trusted(), self.ctx, offset)
    }

    pub fn get(&mut self, r: usize) -> Option<Value> {
        let v = *self.registers.get(r)?;
        Some(self.b.use_var(v))
    }

    pub fn put(&mut self, r: usize, v: Value) -> Option<()> {
        self.b.def_var(*self.registers.get(r)?, v);
        Some(())
    }

    /// Register `r` as a value of type `t`.
    pub fn read(&mut self, r: usize, t: Type) -> Option<Value> {
        let v = self.get(r)?;
        Some(self.narrow(v, t))
    }

    fn narrow(&mut self, v: Value, t: Type) -> Value {
        match t {
            I32 => self.b.ins().ireduce(I32, v),
            F32 => {
                let v = self.b.ins().ireduce(I32, v);
                self.b.ins().bitcast(F32, MemFlagsData::new(), v)
            }
            F64 => self.b.ins().bitcast(F64, MemFlagsData::new(), v),
            _ => v,
        }
    }

    /// `v` as the word of a register: a narrower one is zero-extended in it.
    fn widen(&mut self, v: Value) -> Value {
        match self.b.func.dfg.value_type(v) {
            I64 => v,
            F64 => self.b.ins().bitcast(I64, MemFlagsData::new(), v),
            F32 => {
                let v = self.b.ins().bitcast(I32, MemFlagsData::new(), v);
                self.b.ins().uextend(I64, v)
            }
            _ => self.b.ins().uextend(I64, v),
        }
    }

    pub fn write(&mut self, r: usize, v: Value) -> Option<()> {
        let v = self.widen(v);
        self.put(r, v)
    }

    // ---- control ----

    /// Goes to `out` when `c` is set and on when not.
    fn leave_if(&mut self, c: Value, out: Block, args: &[BlockArg]) {
        let on = self.b.create_block();
        self.b.ins().brif(c, out, args, on, &[]);
        self.b.switch_to_block(on);
    }

    fn trap_block(&mut self, code: u64) -> Block {
        if let Some(&t) = self.traps.get(&code) {
            return t;
        }
        let t = self.b.create_block();
        self.b.set_cold_block(t);
        self.traps.insert(code, t);
        t
    }

    fn trap_if(&mut self, c: Value, code: u64) {
        let t = self.trap_block(code);
        self.leave_if(c, t, &[]);
    }

    fn trap(&mut self, code: u64) {
        let t = self.trap_block(code);
        self.b.ins().jump(t, &[]);
    }

    /// Leaves with the status of a callback unless it returned.
    fn check(&mut self, status: Value) {
        let out = *self.exit.get_or_insert_with(|| {
            let out = self.b.create_block();
            self.b.set_cold_block(out);
            self.b.append_block_param(out, I64);
            out
        });
        self.leave_if(status, out, &[status.into()]);
    }

    fn returned(&mut self) {
        let status = self.constant(WasmCtx::RETURNED);
        self.b.ins().return_(&[status]);
    }

    /// Writes the blocks that leave the function on a trap or for a callback.
    fn leave(&mut self) {
        for (code, block) in std::mem::take(&mut self.traps) {
            self.b.switch_to_block(block);
            let trapped = self.constant(WasmCtx::TRAPPED);
            let code = self.constant(code);
            self.b.ins().store(MemFlagsData::trusted(), code, self.ctx, WasmCtx::TRAP);
            self.b.ins().store(MemFlagsData::trusted(), trapped, self.ctx, WasmCtx::STATUS);
            self.b.ins().return_(&[trapped]);
        }
        if let Some(block) = self.exit {
            self.b.switch_to_block(block);
            let status = self.b.block_params(block)[0];
            self.b.ins().return_(&[status]);
        }
    }

    /// Pays for about `price` instructions, and asks the runtime when the budget is spent.
    fn poll(&mut self, price: i64) {
        let left = self.context(WasmCtx::BUDGET);
        let left = self.b.ins().iadd_imm(left, -price);
        self.b.ins().store(MemFlagsData::trusted(), left, self.ctx, WasmCtx::BUDGET);
        let (stop, on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(stop);
        let spent = self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, left, 0);
        self.b.ins().brif(spent, stop, &[], on, &[]);
        self.b.switch_to_block(stop);
        let status = self.call(self.f.poll, &[self.ctx]);
        self.check(status);
        self.reload();
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(on);
    }

    // ---- the runtime ----

    fn call(&mut self, address: u64, args: &[Value]) -> Value {
        let address = self.constant(address);
        self.call_value(address, args)
    }

    fn call_value(&mut self, address: Value, args: &[Value]) -> Value {
        let (b, convention) = (&mut self.b, self.convention);
        let signature = *self.signatures.entry(args.len()).or_insert_with(|| b.import_signature(callback(convention, args.len())));
        let call = self.b.ins().call_indirect(signature, address, args);
        self.b.inst_results(call)[0]
    }

    /// Takes where memory 0 is from the context: a callback may have grown it.
    fn reload(&mut self) {
        let (base, len) = (self.context(WasmCtx::MEM_BASE), self.context(WasmCtx::MEM_LEN));
        self.b.def_var(self.base, base);
        self.b.def_var(self.len, len);
    }

    fn file(&mut self, r: usize) -> Option<Value> {
        Some(self.b.ins().stack_addr(I64, self.file, Self::word_at(r)?))
    }

    /// Writes registers to the file.
    fn spill(&mut self, registers: impl Iterator<Item = usize>) -> Option<()> {
        for r in registers {
            let v = self.get(r)?;
            self.b.ins().stack_store(I64, v, self.file, Self::word_at(r)?);
        }
        Some(())
    }

    /// Reads registers back from the file. Those that nothing reads later leave no code.
    fn unspill(&mut self, registers: impl Iterator<Item = usize>) -> Option<()> {
        for r in registers {
            let v = self.b.ins().stack_load(I64, I64, self.file, Self::word_at(r)?);
            self.put(r, v)?;
        }
        Some(())
    }

    /// Has the interpreter run instruction `pc`, which reads and writes only the registers given.
    fn step(&mut self, pc: usize, uses: std::ops::Range<usize>, defs: std::ops::Range<usize>) -> Option<()> {
        self.copied += uses.len() + defs.len();
        if self.copied > COPIES {
            return None;
        }
        self.spill(uses)?;
        let (pc, regs, code) = (self.constant(pc as u64), self.file(0)?, self.constant(self.f.this));
        let status = self.call(self.f.step, &[self.ctx, pc, regs, code]);
        self.check(status);
        self.reload();
        self.unspill(defs)
    }

    // ---- instructions ----

    /// Translates instruction `pc`. Whether control goes on to the next.
    fn instruction(&mut self, pc: usize, w: Insn) -> Option<bool> {
        let op = w.op()?;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let all = 0..usize::try_from(self.f.registers).ok()?;
        match op {
            Op::Mov => {
                let v = self.get(a)?;
                self.put(d, v)?;
            }
            Op::LoadInt32 => {
                let v = self.constant(u64::from(w.imm32()));
                self.put(d, v)?;
            }
            Op::LoadInt64 => {
                let v = self.constant(i64::from(w.imm32().cast_signed()).cast_unsigned());
                self.put(d, v)?;
            }
            Op::LoadBits => {
                let Some(&Constant::Bits(bits)) = self.f.code.constants.get(usize::try_from(w.imm32()).ok()?) else { return None };
                let v = self.constant(bits);
                self.put(d, v)?;
            }
            Op::RefNull => {
                let v = self.constant(0);
                self.put(d, v)?;
            }
            Op::Select => {
                let c = self.read(d, I32)?;
                let (x, y) = (self.get(a)?, self.get(b)?);
                let v = self.b.ins().select(c, x, y);
                self.put(d, v)?;
            }
            Op::Jump | Op::JumpLong => {
                let to = *Blocks::targets(self.f, pc)?.first()?;
                self.b.ins().jump(self.at[&to], &[]);
                return Some(false);
            }
            Op::JumpIfZero | Op::JumpIfNonZero | Op::BrOnNull | Op::BrOnNonNull => {
                let to = self.at[Blocks::targets(self.f, pc)?.first()?];
                let on = *self.at.get(&(pc + 1))?;
                let v = if matches!(op, Op::JumpIfZero | Op::JumpIfNonZero) { self.read(a, I32)? } else { self.get(a)? };
                let (yes, no) = if matches!(op, Op::JumpIfNonZero | Op::BrOnNonNull) { (to, on) } else { (on, to) };
                self.b.ins().brif(v, yes, &[], no, &[]);
                return Some(false);
            }
            Op::JumpTable32 => {
                let Some(Constant::JumpTable(cases)) = self.f.code.constants.get(b) else { return None };
                let on = *self.at.get(&(pc + 1))?;
                let mut table = Vec::with_capacity(cases.len());
                for &o in cases.iter() {
                    let to = if o == u32::MAX { on } else { self.at[&Blocks::at(pc, i64::from(o))?] };
                    table.push(self.b.func.dfg.block_call(to, &[]));
                }
                let on = self.b.func.dfg.block_call(on, &[]);
                let table = self.b.create_jump_table(JumpTableData::new(on, &table));
                let x = self.read(a, I32)?;
                self.b.ins().br_table(x, table);
                return Some(false);
            }
            Op::ReturnN => {
                for i in 0..b {
                    let v = self.get(a + i)?;
                    self.b.ins().store(MemFlagsData::trusted(), v, self.io, Self::word_at(i)?);
                }
                self.returned();
                return Some(false);
            }
            Op::Unreachable => {
                self.trap(UNREACHABLE);
                return Some(false);
            }
            Op::GlobalGet | Op::GlobalSet => self.global(d, w.imm32(), op == Op::GlobalSet)?,
            Op::CallFunction => {
                let status = self.call_function(u64::from(w.d()), b, b + a)?;
                self.after_call(status, b)?;
            }
            Op::CallIndirect | Op::CallRef => {
                let (address, what) = match self.f.code.constants.get(d) {
                    Some(&Constant::Indirect { table, ty }) if op == Op::CallIndirect => (self.f.indirect, (u64::from(table) << 32) | u64::from(ty)),
                    _ if op == Op::CallRef => (self.f.call_ref, 0),
                    _ => return None,
                };
                self.spill(b..b + a)?;
                let (what, callee, args) = (self.constant(what), self.get(b + a)?, self.file(b)?);
                let status = self.call(address, &[self.ctx, what, callee, args]);
                self.after_call(status, b)?;
            }
            Op::ReturnCall | Op::ReturnCallIndirect | Op::ReturnCallRef => {
                let results = usize::try_from(self.f.results).ok()?;
                self.step(pc, all, 0..results)?;
                for i in 0..results {
                    let v = self.get(i)?;
                    self.b.ins().store(MemFlagsData::trusted(), v, self.io, Self::word_at(i)?);
                }
                self.returned();
                return Some(false);
            }
            Op::MemLoad | Op::MemStore => {
                let Some(&Constant::MemArg(m)) = self.f.code.constants.get(b) else { return None };
                if m.memory != 0 || self.f.memory64.is_none() || i32::try_from(m.offset).is_err() {
                    self.step(pc, all.clone(), all)?;
                } else if let Some((access, store)) = Access::of(m.op) {
                    self.access(&access, store, d, a, m.offset)?;
                } else {
                    self.vector_access(m.op, d, a, m.offset, 0)?;
                }
            }
            Op::MemorySize | Op::RefFunc => self.step(pc, 0..0, d..d + 1)?,
            Op::MemoryGrow => self.step(pc, a..a + 1, d..d + 1)?,
            Op::MemoryCopy | Op::MemoryFill | Op::MemoryInit => self.step(pc, b..b + 3, 0..0)?,
            _ => {
                if let Some((access, store)) = Access::of(op)
                    && self.f.memory64.is_some()
                {
                    self.access(&access, store, d, a, u64::from(w.b()))?;
                } else if self.vector(op, w)?.is_some() {
                } else if let Some(v) = self.unary(op, a) {
                    self.write(d, v?)?;
                } else if let Some(v) = self.binary(op, a, b) {
                    self.write(d, v?)?;
                } else if !Blocks::targets(self.f, pc)?.is_empty() {
                    return None;
                } else {
                    self.step(pc, all.clone(), all)?;
                    if !Blocks::falls(op) {
                        let status = self.context(WasmCtx::STATUS);
                        self.b.ins().return_(&[status]);
                        return Some(false);
                    }
                }
            }
        }
        Some(true)
    }

    /// The value of an instruction on one scalar: none if it is not one.
    fn unary(&mut self, op: Op, a: usize) -> Option<Option<Value>> {
        let from = match op {
            Op::Clz | Op::Ctz | Op::Popcnt | Op::Eqz | Op::Sext8 | Op::Sext16 | Op::ExtendI32S | Op::ExtendI32U => I32,
            Op::F32SConvertI32 | Op::F32UConvertI32 | Op::F64SConvertI32 | Op::F64UConvertI32 | Op::F32ReinterpretI32 => I32,
            Op::Clz64 | Op::Ctz64 | Op::Popcnt64 | Op::Eqz64 | Op::Sext8To64 | Op::Sext16To64 | Op::Sext32To64 | Op::WrapI64 | Op::RefIsNull | Op::RefAsNonNull => I64,
            Op::F32SConvertI64 | Op::F32UConvertI64 | Op::F64SConvertI64 | Op::F64UConvertI64 | Op::F64ReinterpretI64 => I64,
            Op::F32Neg | Op::F32Abs | Op::F32Sqrt | Op::F32Ceil | Op::F32Floor | Op::F32Trunc | Op::F32Nearest | Op::F64ConvertF32 | Op::I32ReinterpretF32 => F32,
            Op::I32SConvertF32 | Op::I32UConvertF32 | Op::I64SConvertF32 | Op::I64UConvertF32 => F32,
            Op::I32SConvertSatF32 | Op::I32UConvertSatF32 | Op::I64SConvertSatF32 | Op::I64UConvertSatF32 => F32,
            Op::FNeg | Op::FAbs | Op::FSqrt | Op::FCeil | Op::FFloor | Op::FTrunc | Op::FNearest | Op::F32ConvertF64 | Op::I64ReinterpretF64 => F64,
            Op::I32SConvertF64 | Op::I32UConvertF64 | Op::I64SConvertF64 | Op::I64UConvertF64 => F64,
            Op::I32SConvertSatF64 | Op::I32UConvertSatF64 | Op::I64SConvertSatF64 | Op::I64UConvertSatF64 => F64,
            _ => return None,
        };
        let x = match self.read(a, from) {
            Some(x) => x,
            None => return Some(None),
        };
        let (signed, to) = match op {
            Op::I32SConvertF32 | Op::I32SConvertF64 => (true, Some(I32)),
            Op::I32UConvertF32 | Op::I32UConvertF64 => (false, Some(I32)),
            Op::I64SConvertF32 | Op::I64SConvertF64 => (true, Some(I64)),
            Op::I64UConvertF32 | Op::I64UConvertF64 => (false, Some(I64)),
            _ => (false, None),
        };
        if let Some(to) = to {
            self.convertible(x, from, to, signed);
        }
        if op == Op::RefAsNonNull {
            let null = self.b.ins().icmp_imm(IntCC::Equal, x, 0);
            self.trap_if(null, NULL_REFERENCE);
            return Some(Some(x));
        }
        let i = self.b.ins();
        Some(Some(match op {
            Op::Clz | Op::Clz64 => i.clz(x),
            Op::Ctz | Op::Ctz64 => i.ctz(x),
            Op::Popcnt | Op::Popcnt64 => i.popcnt(x),
            Op::Eqz | Op::Eqz64 | Op::RefIsNull => i.icmp_imm(IntCC::Equal, x, 0),
            Op::Sext8 | Op::Sext8To64 => {
                let v = i.ireduce(I8, x);
                self.b.ins().sextend(from, v)
            }
            Op::Sext16 | Op::Sext16To64 => {
                let v = i.ireduce(I16, x);
                self.b.ins().sextend(from, v)
            }
            Op::Sext32To64 => {
                let v = i.ireduce(I32, x);
                self.b.ins().sextend(I64, v)
            }
            Op::ExtendI32S => i.sextend(I64, x),
            Op::ExtendI32U => i.uextend(I64, x),
            Op::WrapI64 => i.ireduce(I32, x),
            // The word stays as it is.
            Op::F32ReinterpretI32 | Op::F64ReinterpretI64 | Op::I32ReinterpretF32 | Op::I64ReinterpretF64 => x,
            Op::F32SConvertI32 | Op::F32SConvertI64 => i.fcvt_from_sint(F32, x),
            Op::F32UConvertI32 | Op::F32UConvertI64 => i.fcvt_from_uint(F32, x),
            Op::F64SConvertI32 | Op::F64SConvertI64 => i.fcvt_from_sint(F64, x),
            Op::F64UConvertI32 | Op::F64UConvertI64 => i.fcvt_from_uint(F64, x),
            Op::F32ConvertF64 => i.fdemote(F32, x),
            Op::F64ConvertF32 => i.fpromote(F64, x),
            Op::I32SConvertF32 | Op::I32SConvertF64 | Op::I32SConvertSatF32 | Op::I32SConvertSatF64 => i.fcvt_to_sint_sat(I32, x),
            Op::I32UConvertF32 | Op::I32UConvertF64 | Op::I32UConvertSatF32 | Op::I32UConvertSatF64 => i.fcvt_to_uint_sat(I32, x),
            Op::I64SConvertF32 | Op::I64SConvertF64 | Op::I64SConvertSatF32 | Op::I64SConvertSatF64 => i.fcvt_to_sint_sat(I64, x),
            Op::I64UConvertF32 | Op::I64UConvertF64 | Op::I64UConvertSatF32 | Op::I64UConvertSatF64 => i.fcvt_to_uint_sat(I64, x),
            Op::F32Neg | Op::FNeg => i.fneg(x),
            Op::F32Abs | Op::FAbs => i.fabs(x),
            Op::F32Sqrt | Op::FSqrt => i.sqrt(x),
            Op::F32Ceil | Op::FCeil => i.ceil(x),
            Op::F32Floor | Op::FFloor => i.floor(x),
            Op::F32Trunc | Op::FTrunc => i.trunc(x),
            Op::F32Nearest | Op::FNearest => i.nearest(x),
            _ => return Some(None),
        }))
    }

    /// The value of an instruction on two scalars: none if it is not one.
    fn binary(&mut self, op: Op, a: usize, b: usize) -> Option<Option<Value>> {
        let t = match op {
            Op::Add32 | Op::Sub32 | Op::Mul32 | Op::And32 | Op::Or32 | Op::Xor32 | Op::Shl32 | Op::Sar32 | Op::Shr32 | Op::Rotl | Op::Rotr => I32,
            Op::DivS | Op::DivU | Op::RemS | Op::RemU => I32,
            Op::Seq32 | Op::Sne32 | Op::Slt32 | Op::SltU | Op::Sgt32 | Op::SgtU | Op::Sle32 | Op::SleU | Op::Sge32 | Op::SgeU => I32,
            Op::Add64 | Op::Sub64 | Op::Mul64 | Op::And64 | Op::Or64 | Op::Xor64 | Op::Shl64 | Op::Sar64 | Op::Shr64 | Op::Rotl64 | Op::Rotr64 => I64,
            Op::DivS64 | Op::DivU64 | Op::RemS64 | Op::RemU64 => I64,
            Op::Seq64 | Op::Sne64 | Op::Slt64 | Op::SltU64 | Op::Sgt64 | Op::SgtU64 | Op::Sle64 | Op::SleU64 | Op::Sge64 | Op::SgeU64 | Op::RefEq => I64,
            Op::F32Add | Op::F32Sub | Op::F32Mul | Op::F32Div | Op::F32CopySign | Op::F32Min | Op::F32Max => F32,
            Op::F32Eq | Op::F32Ne | Op::F32Lt | Op::F32Gt | Op::F32Le | Op::F32Ge => F32,
            Op::FAdd | Op::FSub | Op::FMul | Op::FDiv | Op::FCopySign | Op::FMin | Op::FMax => F64,
            Op::FEq | Op::FNe | Op::FLt | Op::FGt | Op::FLe | Op::FGe => F64,
            _ => return None,
        };
        let (Some(x), Some(mut y)) = (self.read(a, t), self.read(b, t)) else { return Some(None) };
        if matches!(op, Op::DivS | Op::DivU | Op::RemS | Op::RemU | Op::DivS64 | Op::DivU64 | Op::RemS64 | Op::RemU64) {
            y = self.divisor(op, t, x, y);
        }
        let i = self.b.ins();
        Some(Some(match op {
            Op::Add32 | Op::Add64 => i.iadd(x, y),
            Op::Sub32 | Op::Sub64 => i.isub(x, y),
            Op::Mul32 | Op::Mul64 => i.imul(x, y),
            Op::And32 | Op::And64 => i.band(x, y),
            Op::Or32 | Op::Or64 => i.bor(x, y),
            Op::Xor32 | Op::Xor64 => i.bxor(x, y),
            Op::Shl32 | Op::Shl64 => i.ishl(x, y),
            Op::Sar32 | Op::Sar64 => i.sshr(x, y),
            Op::Shr32 | Op::Shr64 => i.ushr(x, y),
            Op::Rotl | Op::Rotl64 => i.rotl(x, y),
            Op::Rotr | Op::Rotr64 => i.rotr(x, y),
            Op::DivS | Op::DivS64 => i.sdiv(x, y),
            Op::DivU | Op::DivU64 => i.udiv(x, y),
            Op::RemS | Op::RemS64 => i.srem(x, y),
            Op::RemU | Op::RemU64 => i.urem(x, y),
            Op::Seq32 | Op::Seq64 | Op::RefEq => i.icmp(IntCC::Equal, x, y),
            Op::Sne32 | Op::Sne64 => i.icmp(IntCC::NotEqual, x, y),
            Op::Slt32 | Op::Slt64 => i.icmp(IntCC::SignedLessThan, x, y),
            Op::SltU | Op::SltU64 => i.icmp(IntCC::UnsignedLessThan, x, y),
            Op::Sgt32 | Op::Sgt64 => i.icmp(IntCC::SignedGreaterThan, x, y),
            Op::SgtU | Op::SgtU64 => i.icmp(IntCC::UnsignedGreaterThan, x, y),
            Op::Sle32 | Op::Sle64 => i.icmp(IntCC::SignedLessThanOrEqual, x, y),
            Op::SleU | Op::SleU64 => i.icmp(IntCC::UnsignedLessThanOrEqual, x, y),
            Op::Sge32 | Op::Sge64 => i.icmp(IntCC::SignedGreaterThanOrEqual, x, y),
            Op::SgeU | Op::SgeU64 => i.icmp(IntCC::UnsignedGreaterThanOrEqual, x, y),
            Op::F32Add | Op::FAdd => i.fadd(x, y),
            Op::F32Sub | Op::FSub => i.fsub(x, y),
            Op::F32Mul | Op::FMul => i.fmul(x, y),
            Op::F32Div | Op::FDiv => i.fdiv(x, y),
            Op::F32CopySign | Op::FCopySign => i.fcopysign(x, y),
            Op::F32Min | Op::FMin => i.fmin(x, y),
            Op::F32Max | Op::FMax => i.fmax(x, y),
            Op::F32Eq | Op::FEq => i.fcmp(FloatCC::Equal, x, y),
            Op::F32Ne | Op::FNe => i.fcmp(FloatCC::NotEqual, x, y),
            Op::F32Lt | Op::FLt => i.fcmp(FloatCC::LessThan, x, y),
            Op::F32Gt | Op::FGt => i.fcmp(FloatCC::GreaterThan, x, y),
            Op::F32Le | Op::FLe => i.fcmp(FloatCC::LessThanOrEqual, x, y),
            Op::F32Ge | Op::FGe => i.fcmp(FloatCC::GreaterThanOrEqual, x, y),
            _ => return Some(None),
        }))
    }

    /// Traps on a division that has no result. What to divide by: `x rem -1` would overflow, and is 0 as `x rem 1` is.
    fn divisor(&mut self, op: Op, t: Type, x: Value, y: Value) -> Value {
        let zero = self.b.ins().icmp_imm(IntCC::Equal, y, 0);
        self.trap_if(zero, DIVIDE_BY_ZERO);
        match op {
            Op::DivS | Op::DivS64 => {
                let least = if t == I32 { i64::from(i32::MIN) } else { i64::MIN };
                let minus = self.b.ins().icmp_imm(IntCC::Equal, y, -1);
                let least = self.b.ins().icmp_imm(IntCC::Equal, x, least);
                let over = self.b.ins().band(minus, least);
                self.trap_if(over, OVERFLOW);
                y
            }
            Op::RemS | Op::RemS64 => {
                let minus = self.b.ins().icmp_imm(IntCC::Equal, y, -1);
                let one = self.b.ins().iconst(t, 1);
                self.b.ins().select(minus, one, y)
            }
            _ => y,
        }
    }

    /// Traps unless the float `x` truncates to a value of type `to`.
    fn convertible(&mut self, x: Value, from: Type, to: Type, signed: bool) {
        let nan = self.b.ins().fcmp(FloatCC::Unordered, x, x);
        self.trap_if(nan, INVALID_CONVERSION);
        // What fits is strictly between the two: both are exact in either type.
        let high = 2f64.powi(i32::try_from(to.bits()).unwrap_or(64) - i32::from(signed));
        let least = if signed { -high } else { 0.0 };
        let (low, high) = if from == F32 {
            #[expect(clippy::cast_possible_truncation, reason = "powers of two")]
            let (least, high) = (least as f32, high as f32);
            let below = if least - 1.0 == least { least.next_down() } else { least - 1.0 };
            (self.b.ins().f32const(below), self.b.ins().f32const(high))
        } else {
            let below = if least - 1.0 == least { least.next_down() } else { least - 1.0 };
            (self.b.ins().f64const(below), self.b.ins().f64const(high))
        };
        let under = self.b.ins().fcmp(FloatCC::LessThanOrEqual, x, low);
        let over = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, x, high);
        let out = self.b.ins().bor(under, over);
        self.trap_if(out, OVERFLOW);
    }

    // ---- memory ----

    fn access(&mut self, access: &Access, store: bool, d: usize, a: usize, offset: u64) -> Option<()> {
        let value = if store { Some(self.get(d)?) } else { None };
        let (at, offset) = self.address(a, offset, access.bytes)?;
        let flags = MemFlagsData::new().with_notrap();
        let t = access.ty();
        if let Some(v) = value {
            let v = if t == I64 { v } else { self.b.ins().ireduce(t, v) };
            self.b.ins().store(flags, v, at, offset);
            return Some(());
        }
        let v = self.b.ins().load(t, flags, at, offset);
        let full = if access.wide { I64 } else { I32 };
        let v = match (t == full, access.signed) {
            (true, _) => v,
            (false, true) => self.b.ins().sextend(full, v),
            (false, false) => self.b.ins().uextend(full, v),
        };
        self.write(d, v)
    }

    /// Where `size` bytes at the index in register `a` and `offset` are, once it is certain that the memory has them.
    pub fn address(&mut self, a: usize, offset: u64, size: u8) -> Option<(Value, i32)> {
        let behind = i32::try_from(offset).ok()?;
        let (base, len) = (self.b.use_var(self.base), self.b.use_var(self.len));
        let index = self.get(a)?;
        let reach = offset + u64::from(size);
        if self.f.memory64 == Some(true) {
            // The sum may overflow; the length may not reach that far.
            let reach = self.constant(reach);
            let (end, wraps) = self.b.ins().uadd_overflow(index, reach);
            self.trap_if(wraps, WasmCtx::OUT_OF_BOUNDS);
            let out = self.b.ins().icmp(IntCC::UnsignedGreaterThan, end, len);
            self.trap_if(out, WasmCtx::OUT_OF_BOUNDS);
            return Some((self.b.ins().iadd(base, index), behind));
        }
        let i = self.b.ins().ireduce(I32, index);
        let i = self.b.ins().uextend(I64, i);
        // The memory never shrinks, so an index is checked once. The sum of index and reach cannot overflow.
        if self.within.get(&index).is_none_or(|&known| known < reach) {
            let limit = self.b.ins().iadd_imm(len, -i64::try_from(reach).ok()?);
            let out = self.b.ins().icmp(IntCC::SignedGreaterThan, i, limit);
            self.trap_if(out, WasmCtx::OUT_OF_BOUNDS);
            self.within.insert(index, reach);
        }
        Some((self.b.ins().iadd(base, i), behind))
    }

    // ---- globals ----

    fn global(&mut self, d: usize, g: u32, set: bool) -> Option<()> {
        let index = usize::try_from(g).ok()?;
        let narrow = match self.f.globals.get(index)? {
            WasmValType::I32 | WasmValType::F32 => true,
            WasmValType::I64 | WasmValType::F64 => false,
            t => {
                // The collector has to know of a reference that is stored, and a vector takes two registers.
                let span = d..d + if *t == WasmValType::V128 { 2 } else { 1 };
                if set {
                    self.spill(span.clone())?;
                }
                let (g, regs, how) = (self.constant(u64::from(g)), self.file(d)?, self.constant(u64::from(set)));
                self.call(self.f.global, &[self.ctx, g, regs, how]);
                return if set { Some(()) } else { self.unspill(span) };
            }
        };
        let cells = self.context(WasmCtx::GLOBALS);
        let cell = self.word(cells, index)?;
        if set {
            let v = self.get(d)?;
            self.b.ins().store(MemFlagsData::trusted(), v, cell, 0);
            return Some(());
        }
        let v = if narrow { self.b.ins().uload32(MemFlagsData::trusted(), cell, 0) } else { self.b.ins().load(I64, MemFlagsData::trusted(), cell, 0) };
        self.put(d, v)
    }

    // ---- calls ----

    /// Takes the results of a call, which are at the start of its window.
    fn after_call(&mut self, status: Value, window: usize) -> Option<()> {
        self.check(status);
        self.reload();
        // What lies above the window is the callee's.
        self.unspill(window..usize::try_from(self.f.registers).ok()?)
    }

    /// Calls function `index` with the argument words in registers `from..to`: straight into its machine code when it is
    /// this module's, has some and there is native stack left, else through the executor.
    fn call_function(&mut self, index: u64, from: usize, to: usize) -> Option<Value> {
        let Some(local) = index.checked_sub(u64::from(self.f.imports)) else { return self.call_out(index, from, to) };
        let (slow, near, join) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(slow);
        self.b.append_block_param(join, I64);
        let cell = self.constant(self.f.entries + local * 8);
        let entry = self.b.ins().load(I64, MemFlagsData::trusted(), cell, 0);
        self.b.ins().brif(entry, near, &[], slow, &[]);
        self.b.switch_to_block(near);
        let (here, limit) = (self.file(0)?, self.context(WasmCtx::LIMIT));
        let deep = self.b.ins().icmp(IntCC::UnsignedLessThan, here, limit);
        self.leave_if(deep, slow, &[]);
        self.spill(from + WasmCtx::PARAMS..to)?;
        let mut args = vec![self.ctx, self.file(from)?];
        for r in from..from + WasmCtx::PARAMS {
            // The callee reads no more of them than it has parameters.
            let v = if r < to { self.get(r)? } else { self.constant(0) };
            args.push(v);
        }
        let status = self.call_value(entry, &args);
        self.b.ins().jump(join, &[status.into()]);
        self.b.switch_to_block(slow);
        let status = self.call_out(index, from, to)?;
        self.b.ins().jump(join, &[status.into()]);
        self.b.switch_to_block(join);
        Some(self.b.block_params(join)[0])
    }

    fn call_out(&mut self, index: u64, from: usize, to: usize) -> Option<Value> {
        self.spill(from..to)?;
        let (index, args) = (self.constant(index), self.file(from)?);
        Some(self.call(self.f.call, &[self.ctx, index, args]))
    }
}
