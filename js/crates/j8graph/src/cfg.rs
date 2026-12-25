//! Blocks, loops and register liveness of a function's instructions (Discussion #153): what the graph builder walks.

use alloc::vec;
use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op};

use crate::unit::Unit;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Self {
        Bits(vec![0; n.div_ceil(64)])
    }

    pub fn get(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
    }

    fn set(&mut self, i: usize, on: bool) {
        if let Some(w) = self.0.get_mut(i / 64) {
            if on {
                *w |= 1 << (i % 64);
            } else {
                *w &= !(1 << (i % 64));
            }
        }
    }

    fn union(&mut self, o: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= *b;
        }
    }

    fn all(n: usize) -> Self {
        let mut b = Bits::new(n);
        for i in 0..n {
            b.set(i, true);
        }
        b
    }
}

pub struct Cfg {
    /// The registers of a frame.
    pub regs: usize,
    pub block_of: Vec<u32>,
    pub starts: Vec<usize>,
    /// `(header, back edge)` of every loop.
    pub loops: Vec<(usize, usize)>,
    /// The registers live before each instruction.
    pub live: Vec<Bits>,
    /// The builder can compile the function: no handlers, no generator state.
    pub ok: bool,
}

/// The registers an instruction reads and writes.
#[derive(Default)]
pub struct UseDef {
    pub uses: Vec<usize>,
    pub defs: Vec<usize>,
    /// It may read any register.
    all: bool,
}

impl UseDef {
    /// Of an instruction compiled from JavaScript.
    pub fn js(w: Insn, regs: usize) -> UseDef {
        let Some(op) = w.op() else { return UseDef { all: true, ..UseDef::default() } };
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let range = |from: usize, n: usize| (from..from + n).collect::<Vec<usize>>();
        let mut u = UseDef::default();
        match op {
            // Results into `d` only.
            Op::LoadInt
            | Op::LoadConst
            | Op::LoadUndefined
            | Op::LoadNull
            | Op::LoadTrue
            | Op::LoadFalse
            | Op::LoadHole
            | Op::NewObject
            | Op::NewObjectEmpty
            | Op::NewArray
            | Op::NewArrayEmpty
            | Op::GetTemplateObject
            | Op::NewUnmappedArguments
            | Op::NewRestParameter
            | Op::LoadGlobal
            | Op::LoadGlobalTypeof
            | Op::LoadModule
            | Op::LoadNewTarget
            | Op::NewRegExp => u.defs.push(d),
            // `d` is read.
            Op::StoreGlobal | Op::StoreGlobalSloppy | Op::StoreModule | Op::CheckHole | Op::CheckSuperCalled | Op::CheckSuperNotCalled | Op::CheckSuperConstructor => u.uses.push(d),
            Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::StoreContext | Op::StoreLookupStrict | Op::StoreLookupSloppy | Op::StoreLookupHoisting | Op::InitializeLookupThis => {
                u.uses.extend([d, a]);
            }
            Op::SetKeyed | Op::SetKeyedSloppy | Op::DefineKeyed | Op::DefineInLiteral | Op::DefineInLiteralNamed | Op::SetInArrayLiteral | Op::DefineKeyedNamed => u.uses.extend([d, a, b]),
            Op::GetNamedSuper | Op::NewCatchContext | Op::NewWithContext => {
                u.uses.extend([d, a]);
                u.defs.push(d);
            }
            Op::LoopInc => {
                u.uses.extend([a, b]);
                u.defs.push(a);
            }
            Op::Call | Op::Construct | Op::CallSpread | Op::ConstructSpread => {
                u.uses.extend(range(b, 2 + a));
                u.defs.push(d);
            }
            Op::CallNamed | Op::CallGlobal => {
                u.uses.extend(range(b, 2 + a));
                u.defs.push(b);
            }
            Op::ConstructForward => {
                u.uses.extend([b, b + 1]);
                u.defs.push(d);
                u.all = true;
            }
            Op::CallRuntime | Op::CallIntrinsic | Op::CallJsRuntime => u.uses.extend(range(b, a)),
            Op::ForInPrepare => {
                u.uses.push(a);
                u.defs.extend(range(d, 3));
            }
            Op::IteratorNext => {
                u.uses.extend([a, a + 1, a + 3]);
                u.defs.extend([d, b, a + 3]);
            }
            Op::IteratorStart => {
                u.uses.push(a);
                u.defs.extend([d, d + 3]);
            }
            Op::IteratorReturn => {
                u.uses.extend([a, a + 3]);
                u.defs.extend([d, a, a + 3]);
            }
            Op::ForInNext => {
                u.uses.push(a);
                u.uses.extend(range(b, 4));
                u.defs.push(d);
            }
            Op::FindConstructor => {
                u.uses.extend([a, b]);
                u.defs.extend([d, d + 1]);
            }
            Op::ReturnN => u.uses.extend(range(a, b)),
            Op::JumpTable => u.uses.push(a),
            Op::NewMappedArguments | Op::SuspendGenerator | Op::ResumeGenerator | Op::GeneratorSwitch | Op::Debugger => u.all = true,
            _ => {
                let spec = op.spec();
                let [p, q, r] = spec.args();
                match spec.fmt() {
                    Fmt::B => {
                        for (arg, x) in [(p, a), (q, b)] {
                            if arg == Arg::Reg {
                                u.uses.push(x);
                            }
                        }
                    }
                    Fmt::U => {
                        if p == Arg::Reg {
                            u.defs.push(d);
                        }
                    }
                    Fmt::R | Fmt::I => {
                        for (arg, x) in [(q, a), (r, b)] {
                            if arg == Arg::Reg {
                                u.uses.push(x);
                            }
                        }
                        if p == Arg::Reg {
                            u.defs.push(d);
                        }
                    }
                }
            }
        }
        u.uses.retain(|&x| x < regs);
        u.defs.retain(|&x| x < regs);
        u
    }
}

impl Cfg {
    pub fn new(f: Unit<'_>) -> Self {
        let n = f.len();
        let regs = f.registers();
        let mut start = vec![false; n + 1];
        start[0] = true;
        let mut loops = Vec::new();
        let mut ok = !f.has_handlers();
        let succs: Vec<Vec<usize>> = (0..n).map(|pc| Self::targets(f, pc)).collect();
        for pc in 0..n {
            let w = f.insn(pc);
            let Some(op) = w.op() else {
                ok = false;
                continue;
            };
            // A jump table may only fall through.
            if !succs[pc].is_empty() || !Self::falls(op) || op == Op::JumpTable32 {
                start[pc + 1] = true;
            }
            for &t in &succs[pc] {
                ok &= t < n;
                start[t.min(n)] = true;
                if t <= pc {
                    loops.push((t, pc));
                }
            }
            if matches!(op, Op::SuspendGenerator | Op::ResumeGenerator | Op::GeneratorSwitch) {
                ok = false;
            }
        }
        let mut starts = Vec::new();
        let mut block_of = vec![0u32; n];
        for pc in 0..n {
            if start[pc] {
                starts.push(pc);
            }
            block_of[pc] = u32::try_from(starts.len() - 1).unwrap_or(0);
        }
        let ud: Vec<UseDef> = (0..n).map(|pc| f.use_def(pc)).collect();
        let mut live = vec![Bits::new(regs); n + 1];
        let mut changed = ok;
        if !ok {
            live = vec![Bits::all(regs); n + 1];
        }
        while changed {
            changed = false;
            for pc in (0..n).rev() {
                let op = f.insn(pc).op();
                let mut out = Bits::new(regs);
                if op.is_some_and(Self::falls) {
                    out.union(&live[pc + 1]);
                }
                for &t in &succs[pc] {
                    out.union(&live[t.min(n)]);
                }
                let u = &ud[pc];
                for &x in &u.defs {
                    out.set(x, false);
                }
                if u.all {
                    out = Bits::all(regs);
                }
                for &x in &u.uses {
                    out.set(x, true);
                }
                if out != live[pc] {
                    live[pc] = out;
                    changed = true;
                }
            }
        }
        Cfg { regs, block_of, starts, loops, live, ok }
    }

    /// Whether control can go on to the next instruction.
    pub fn falls(op: Op) -> bool {
        !matches!(
            op,
            Op::Jump
                | Op::JumpLong
                | Op::JumpLoop
                | Op::Return
                | Op::ReturnN
                | Op::Throw
                | Op::ReThrow
                | Op::Unreachable
                | Op::Abort
                | Op::ReturnCall
                | Op::ReturnCallIndirect
                | Op::ReturnCallRef
                | Op::ThrowTag
                | Op::ThrowRef
        )
    }

    /// The instruction `off` instructions from `pc`.
    pub fn at(pc: usize, off: i64) -> usize {
        usize::try_from(i64::try_from(pc).unwrap_or(i64::MAX) + off).unwrap_or(usize::MAX)
    }

    /// The branch targets of the instruction at `pc`, besides falling through.
    pub fn targets(f: Unit<'_>, pc: usize) -> Vec<usize> {
        let w = f.insn(pc);
        let Some(op) = w.op() else { return Vec::new() };
        match op {
            Op::JumpLong => vec![Self::at(pc, i64::from(w.imm32().cast_signed()))],
            Op::JumpTable | Op::JumpTable32 => match f.constant(usize::from(w.b())) {
                Some(Constant::JumpTable(t)) => t.iter().filter(|&&o| o != u32::MAX).map(|&o| Self::at(pc, i64::from(o))).collect(),
                _ => Vec::new(),
            },
            Op::GeneratorSwitch => Vec::new(),
            _ if op.spec().fmt() == Fmt::B && op.spec().args()[2] == Arg::Off => vec![Self::at(pc, i64::from(w.off()))],
            _ => Vec::new(),
        }
    }

    pub fn loop_at(&self, at: usize) -> Option<(usize, usize)> {
        self.loops.iter().copied().find(|&(_, j)| j == at)
    }

    pub fn enclosing(&self, pc: usize) -> Vec<(usize, usize)> {
        let mut v: Vec<(usize, usize)> = self.loops.iter().copied().filter(|&(h, j)| h <= pc && pc <= j).collect();
        v.sort_by_key(|&(h, j)| j - h);
        v
    }
}
