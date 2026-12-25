//! Emitting WebAssembly function bodies in the instruction set (Discussion #153): instructions over
//! registers, forward labels, the constant pool and the `try_table` handlers.
//!
//! Registers: the parameters from `r0`, then the locals, then the operand stack. A value takes its natural width: a
//! `v128` is the register pair `r`, `r + 1`, any other value one register. Branches have 16-bit offsets; a function
//! whose forward branches outgrow them is compiled again in long mode, where they go through `jl`.

use alloc::vec::Vec;
use std::collections::HashMap;

use j8bytecode::{Code, Constant, Insn, Op, WasmHandler};

use super::WasmError;

/// A forward branch target.
#[derive(Default)]
pub(super) struct Label {
    refs: Vec<u32>,
}

pub(super) struct Emitter {
    insns: Vec<Insn>,
    constants: Vec<Constant>,
    /// Where each `Bits` (tag 0) and `V128` (tag 1) constant is in the pool: dedup without scanning it.
    shared: HashMap<(u8, u128), usize, rustc_hash::FxBuildHasher>,
    pub(super) handlers: Vec<WasmHandler>,
    /// One past the highest register used.
    registers: u32,
    /// The instruction that last defined a value and only wrote its `d`, while nothing jumps between it and here.
    last: Option<u32>,
    long: bool,
    /// A forward branch did not fit: compile again in long mode.
    pub(super) overflow: bool,
}

impl Emitter {
    pub(super) fn new(registers: u32, long: bool) -> Self {
        Self { insns: Vec::new(), constants: Vec::new(), shared: HashMap::default(), handlers: Vec::new(), registers, last: None, long, overflow: false }
    }

    pub(super) fn finish(self, params: u16) -> Result<Code, WasmError> {
        let registers = u16::try_from(self.registers).map_err(|_| WasmError::unsupported(0, "more than 65536 registers"))?;
        if self.constants.len() > usize::from(u16::MAX) {
            return Err(WasmError::unsupported(0, "more than 65536 constants"));
        }
        Ok(Code { insns: self.insns.into(), constants: self.constants.into(), params, registers, ..Code::default() })
    }

    /// The index of the next instruction.
    pub(super) fn pc(&self) -> u32 {
        u32::try_from(self.insns.len()).unwrap_or(u32::MAX)
    }

    /// Notes that register `r` (and `r + width - 1`) is used.
    pub(super) fn touch(&mut self, r: u32) {
        self.registers = self.registers.max(r + 1);
    }

    fn push(&mut self, w: Insn) -> u32 {
        let pc = self.pc();
        self.insns.push(w);
        self.last = None;
        pc
    }

    /// `R` / `I`: `op d, a, b`.
    pub(super) fn op(&mut self, op: Op, d: u32, a: u32, b: u32) -> u32 {
        self.push(Insn::dab(op, Self::field(d), Self::field(a), Self::field(b)))
    }

    /// `U`: `op d, imm32`.
    pub(super) fn wide(&mut self, op: Op, d: u32, imm: u32) -> u32 {
        self.push(Insn::wide(op, Self::field(d), imm))
    }

    /// An instruction that writes only its `d`: `local.set` may retarget it.
    pub(super) fn define(&mut self, op: Op, d: u32, a: u32, b: u32) {
        let at = self.op(op, d, a, b);
        self.last = Some(at);
    }

    pub(super) fn define_wide(&mut self, op: Op, d: u32, imm: u32) {
        let at = self.wide(op, d, imm);
        self.last = Some(at);
    }

    fn field(v: u32) -> u16 {
        u16::try_from(v).unwrap_or(u16::MAX)
    }

    /// The last instruction, when it defined register `d` and nothing joins after it: taken out, to be put back
    /// with another destination.
    pub(super) fn take_definition(&mut self, d: u32) -> Option<Insn> {
        let at = self.last.take()?;
        let w = self.insns[at as usize];
        (u32::from(w.d()) == d && at + 1 == self.pc()).then(|| {
            self.insns.pop();
            w
        })
    }

    /// Puts back a definition taken out by `take_definition`, writing `d`.
    pub(super) fn redefine(&mut self, w: Insn, d: u32) {
        let w = if w.op().is_some_and(|op| op.spec().fmt() == j8bytecode::Fmt::U) {
            Insn::wide(w.op().unwrap_or(Op::Mov), Self::field(d), w.imm32())
        } else {
            Insn::dab(w.op().unwrap_or(Op::Mov), Self::field(d), w.a(), w.b())
        };
        self.push(w);
    }

    /// Copies `width` registers.
    pub(super) fn mov(&mut self, d: u32, a: u32, width: u32) {
        if d != a {
            for i in 0..width {
                self.op(Op::Mov, d + i, a + i, 0);
            }
        }
    }

    // ---- the pool ----

    pub(super) fn constant(&mut self, c: Constant) -> u32 {
        let key = match c {
            Constant::Bits(b) => Some((0, u128::from(b))),
            Constant::V128(v) => Some((1, u128::from_le_bytes(v))),
            _ => None,
        };
        let i = match key {
            Some(key) => *self.shared.entry(key).or_insert_with(|| {
                self.constants.push(c);
                self.constants.len() - 1
            }),
            None => {
                self.constants.push(c);
                self.constants.len() - 1
            }
        };
        u32::try_from(i).unwrap_or(u32::MAX)
    }

    // ---- branches ----

    /// A join point: nothing before it may be rewritten.
    pub(super) fn join(&mut self) {
        self.last = None;
    }

    /// `B`: `op a, b, label`, forward.
    pub(super) fn branch(&mut self, op: Op, a: u32, b: u32, label: &mut Label) {
        if self.long {
            // jcc .+2 ; j .+2 ; jl label
            if op != Op::Jump {
                self.push(Insn::branch(op, Self::field(a), Self::field(b), 2));
                self.push(Insn::branch(Op::Jump, 0, 0, 2));
            }
            let at = self.push(Insn::wide(Op::JumpLong, 0, 0));
            label.refs.push(at);
        } else {
            let at = self.push(Insn::branch(op, Self::field(a), Self::field(b), 0));
            label.refs.push(at);
        }
    }

    pub(super) fn jump(&mut self, label: &mut Label) {
        self.branch(Op::Jump, 0, 0, label);
    }

    pub(super) fn bind(&mut self, label: &mut Label) {
        let target = self.pc();
        self.join();
        for at in core::mem::take(&mut label.refs) {
            self.patch(at, target);
        }
    }

    fn patch(&mut self, at: u32, target: u32) {
        let w = self.insns[at as usize];
        let delta = i64::from(target) - i64::from(at);
        let op = w.op().unwrap_or(Op::Jump);
        self.insns[at as usize] = if op == Op::JumpLong {
            Insn::wide(op, w.d(), i32::try_from(delta).unwrap_or(i32::MAX).cast_unsigned())
        } else {
            let off = i16::try_from(delta).unwrap_or_else(|_| {
                self.overflow = true;
                0
            });
            Insn::branch(op, w.a(), w.b(), off)
        };
    }

    /// `B`: `op a, b` back to the instruction `target`.
    pub(super) fn branch_back(&mut self, op: Op, a: u32, b: u32, target: u32) {
        let delta = i64::from(target) - i64::from(self.pc());
        match i16::try_from(delta) {
            Ok(off) => {
                self.push(Insn::branch(op, Self::field(a), Self::field(b), off));
            }
            Err(_) => {
                if op != Op::Jump {
                    self.push(Insn::branch(op, Self::field(a), Self::field(b), 2));
                    self.push(Insn::branch(Op::Jump, 0, 0, 2));
                }
                let delta = i64::from(target) - i64::from(self.pc());
                self.push(Insn::wide(Op::JumpLong, 0, i32::try_from(delta).unwrap_or(i32::MIN).cast_unsigned()));
            }
        }
    }

    /// `jtab 0, a, #k` over `cases` targets, each an instruction index bound later with `bind_case`.
    pub(super) fn jump_table(&mut self, a: u32, cases: usize) -> (u32, u32) {
        let k = self.constant(Constant::JumpTable(alloc::vec![u32::MAX; cases].into_boxed_slice()));
        let at = self.op(Op::JumpTable32, 0, a, k);
        (at, k)
    }

    pub(super) fn bind_case(&mut self, (at, k): (u32, u32), case: usize, target: u32) {
        if let Some(Constant::JumpTable(t)) = self.constants.get_mut(k as usize) {
            t[case] = target - at;
        }
    }
}
