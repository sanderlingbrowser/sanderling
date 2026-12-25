//! The instructions WebAssembly compiles to, as graph nodes. Their types are known, so nothing is speculated and
//! nothing deoptimizes: what is not machine code here goes to the executor's callbacks (`WasmJitFunction`) over a
//! register file in the frame.
//!
//! Memory 0's base and length and, for each number global the function uses, its address and its value are registers
//! behind the function's own: a callback, which may grow the memory, set a global or let the collector move the
//! globals, defines them again, and the builder's merges keep them in SSA like any other.
//!
//! A register is a 64-bit word to the interpreter and has no type of its own. Its values here have the type of what
//! computed them; where paths meet, constants and words from outside (`soft`) take the type of the others, and values
//! of different types meet as words.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op as Bc, WasmValType};
use j8executor::{WasmCtx, WasmJitFunction};
use j8ir::{Access, B, Kind, Op, Rep, V, scalar};

use crate::build::{Act, Builder, Fact, Flow, Heap, R, Region, Reject, St};
use crate::cfg::{Bits, Cfg, UseDef};
use crate::unit::Unit;

const DIVIDE_BY_ZERO: u64 = 1;
const OVERFLOW: u64 = 2;
const INVALID_CONVERSION: u64 = 3;
const NULL_REFERENCE: u64 = 9;

/// The most runs of a jump table compared one by one whatever its targets.
const SEARCHED: usize = 16;

/// The bounds checks remembered on a path.
const CHECKS: usize = 32;

/// A function and the registers the builder adds to it.
pub struct Wasm<'e> {
    f: &'e WasmJitFunction<'e>,
    /// The function's own registers.
    n: usize,
    /// The number globals it uses.
    cells: Vec<u32>,
}

impl<'e> Wasm<'e> {
    pub fn new(f: &'e WasmJitFunction<'e>) -> Self {
        let n = usize::try_from(f.registers.max(f.params)).unwrap_or(0);
        let mut me = Wasm { f, n, cells: Vec::new() };
        let used: BTreeSet<u32> = f.code.insns.iter().filter(|w| matches!(w.op(), Some(Bc::GlobalGet | Bc::GlobalSet)) && me.numeric(w.imm32()).is_some()).map(|w| w.imm32()).collect();
        me.cells = used.into_iter().collect();
        me
    }

    pub fn len(&self) -> usize {
        self.f.code.insns.len()
    }

    pub fn has_loops(&self) -> bool {
        (0..self.len()).any(|pc| Cfg::targets(Unit::Wasm(self), pc).iter().any(|&t| t <= pc))
    }

    pub fn registers(&self) -> usize {
        self.n + 2 + 2 * self.cells.len()
    }

    pub fn insn(&self, pc: usize) -> Insn {
        self.f.code.insns[pc]
    }

    pub fn constant(&self, k: usize) -> Option<&'e Constant> {
        self.f.code.constants.get(k)
    }

    fn mem_base(&self) -> usize {
        self.n
    }

    fn mem_len(&self) -> usize {
        self.n + 1
    }

    /// The registers of the address and the value of number global `g`.
    fn cell(&self, g: u32) -> Option<(usize, usize)> {
        let i = self.cells.binary_search(&g).ok()?;
        Some((self.n + 2 + 2 * i, self.n + 3 + 2 * i))
    }

    /// The type of global `g` when it is a number, whose word machine code reaches in place.
    fn numeric(&self, g: u32) -> Option<Rep> {
        match self.f.globals.get(usize::try_from(g).ok()?)? {
            WasmValType::I32 => Some(Rep::I32),
            WasmValType::I64 => Some(Rep::I64),
            WasmValType::F32 => Some(Rep::F32),
            WasmValType::F64 => Some(Rep::F64),
            WasmValType::V128 | WasmValType::Ref(_) => None,
        }
    }

    /// The registers global `g` takes from `d` on: a `v128` has two.
    fn span(&self, g: u32, d: usize) -> core::ops::Range<usize> {
        let wide = usize::try_from(g).is_ok_and(|g| matches!(self.f.globals.get(g), Some(WasmValType::V128)));
        d..(d + 1 + usize::from(wide)).min(self.n)
    }

    /// The other number globals of the type of `g`: two imports may be the same global.
    fn aliases(&self, g: u32) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.cells.iter().copied().filter(move |&h| h != g && self.numeric(h) == self.numeric(g)).filter_map(|h| self.cell(h))
    }

    /// The argument registers `from..to` of a call.
    fn window(op: Bc, w: Insn) -> Option<(usize, usize)> {
        let (a, b) = (usize::from(w.a()), usize::from(w.b()));
        match op {
            Bc::CallFunction => Some((b, b + a)),
            Bc::CallIndirect | Bc::CallRef => Some((b, b + a + 1)),
            _ => None,
        }
    }

    /// The access of a load or a store machine code does itself (memory 0, a known index width).
    fn access(&self, op: Bc) -> Option<(Access, bool)> {
        self.f.memory64?;
        Access::load(op).map(|a| (a, false)).or_else(|| Access::store(op).map(|a| (a, true)))
    }

    pub fn use_def(&self, pc: usize) -> UseDef {
        let w = self.insn(pc);
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let mut u = UseDef::default();
        let Some(op) = w.op() else { return u };
        match op {
            Bc::Mov => {
                u.uses.push(a);
                u.defs.push(d);
            }
            Bc::Select => {
                u.uses.extend([d, a, b]);
                u.defs.push(d);
            }
            Bc::LoadInt32 | Bc::LoadInt64 | Bc::LoadBits | Bc::RefNull => u.defs.push(d),
            Bc::GlobalGet | Bc::GlobalSet => match (self.cell(w.imm32()), op == Bc::GlobalSet) {
                (Some((_, value)), false) => {
                    u.uses.push(value);
                    u.defs.push(d);
                }
                (Some((address, value)), true) => {
                    u.uses.extend([d, address]);
                    u.uses.extend(self.aliases(w.imm32()).flat_map(|(a, v)| [a, v]));
                    u.defs.push(value);
                }
                (None, false) => u.defs.extend(self.span(w.imm32(), d)),
                (None, true) => u.uses.extend(self.span(w.imm32(), d)),
            },
            Bc::JumpIfZero | Bc::JumpIfNonZero | Bc::BrOnNull | Bc::BrOnNonNull | Bc::JumpTable32 => u.uses.push(a),
            Bc::Jump | Bc::JumpLong | Bc::Unreachable => {}
            Bc::ReturnN => u.uses.extend(a..a + b),
            Bc::CallFunction | Bc::CallIndirect | Bc::CallRef => {
                let (from, to) = Self::window(op, w).unwrap_or_default();
                u.uses.extend(from..to);
                u.defs.extend(from..self.registers());
            }
            _ => {
                if let Some((_, store)) = self.access(op) {
                    u.uses.extend([a, self.mem_base(), self.mem_len()]);
                    if store { u.uses.push(d) } else { u.defs.push(d) }
                } else if scalar(op).is_some() {
                    let [_, q, r] = op.spec().args();
                    u.uses.extend([(q, a), (r, b)].into_iter().filter(|(arg, _)| *arg == Arg::Reg).map(|(_, x)| x));
                    u.defs.push(d);
                } else {
                    // The interpreter runs it: it may read any register.
                    u.uses.extend(0..self.n);
                    u.defs.extend(self.n..self.registers());
                }
            }
        }
        u
    }
}

impl<'e> Builder<'e, '_> {
    // ---- nodes ----

    fn bits(&mut self, rep: Rep, bits: u64) -> V {
        self.emit(Op::Bits(Self::narrow(rep, bits)), rep)
    }

    fn narrow(rep: Rep, bits: u64) -> u64 {
        if matches!(rep, Rep::I32 | Rep::F32) { bits & 0xFFFF_FFFF } else { bits }
    }

    fn known_bits(&self, v: V) -> Option<u64> {
        match self.g.op(v) {
            Op::Bits(k) => Some(*k),
            _ => None,
        }
    }

    fn scalar(&mut self, op: Bc, a: V, b: Option<V>) -> R<V> {
        let (_, to) = scalar(op).ok_or(Reject::Unsupported)?;
        Ok(self.emit(Op::Scalar(op, a, b), to))
    }

    fn load_at(&mut self, access: Access, base: V, off: i32) -> V {
        self.emit(Op::Load(access, base, off), access.rep)
    }

    fn store_word(&mut self, base: V, off: i32, v: V) {
        self.emit(Op::Store(Access::word(), base, off, v), Rep::None);
    }

    fn context(&mut self, off: i32) -> V {
        self.load_at(Access::word(), self.ctx, off)
    }

    fn file(&mut self, r: usize) -> R<V> {
        let r = u32::try_from(r).map_err(|_| Reject::Unsupported)?;
        Ok(self.emit(Op::File(r), Rep::I64))
    }

    /// The offset of word `i`.
    fn word_at(i: usize) -> R<i32> {
        i32::try_from(i * 8).map_err(|_| Reject::Unsupported)
    }

    // ---- types ----

    /// Whether `v` is a word whose type nothing here says: it takes the type it is needed at.
    fn is_soft(&self, v: V) -> bool {
        self.known_bits(v).is_some() || self.soft.contains(&v)
    }

    fn meet(a: Rep, b: Rep) -> Rep {
        if a == b { a } else { Rep::I64 }
    }

    /// The type `vals` meet at; `widened` is what an earlier round learned from a loop's back edges.
    pub(super) fn wasm_rep(&self, vals: &[V], widened: Option<Rep>) -> Rep {
        let hard = vals.iter().filter(|v| !self.is_soft(**v)).map(|v| self.g.rep(*v)).chain(widened).reduce(Self::meet);
        hard.or_else(|| vals.iter().map(|v| self.g.rep(*v)).reduce(Self::meet)).unwrap_or(Rep::I64)
    }

    /// A merge of soft values is one.
    pub(super) fn wasm_phi(&mut self, phi: V, vals: &[V]) {
        if vals.iter().all(|v| self.is_soft(*v)) {
            self.soft.insert(phi);
        }
    }

    /// The node for `v` at type `rep`, when it is another one.
    fn cast(&self, v: V, rep: Rep) -> Result<V, Op> {
        let have = self.g.rep(v);
        if have == rep {
            return Ok(v);
        }
        match *self.g.op(v) {
            Op::Bits(k) => Err(Op::Bits(Self::narrow(rep, k))),
            Op::Cast(x) if self.g.rep(x) == rep && (matches!(have, Rep::I64 | Rep::F64) || matches!(rep, Rep::I32 | Rep::F32)) => Ok(x),
            _ => Err(Op::Cast(v)),
        }
    }

    fn as_rep(&mut self, v: V, rep: Rep) -> V {
        self.cast(v, rep).unwrap_or_else(|op| self.emit(op, rep))
    }

    /// `as_rep` at the end of block `p`.
    pub(super) fn wasm_convert(&mut self, p: B, v: V, rep: Rep) -> V {
        self.cast(v, rep).unwrap_or_else(|op| self.emit_before_end(p, op, rep))
    }

    /// The type `v` on a back edge asks of the header's `phi`, when the phi's own does not hold it: `None` when it
    /// does. `seen` is what earlier rounds learned.
    pub(super) fn wasm_widen(&self, phi: V, v: V, seen: Option<Rep>) -> Option<Rep> {
        let (want, have) = (self.g.rep(phi), self.g.rep(v));
        if want == have || self.is_soft(v) {
            return None;
        }
        // Whether only soft values entered the loop: the phi's type was a guess.
        let open = matches!(self.g.op(phi), Op::Phi(ins) if ins.iter().all(|x| self.is_soft(*x)));
        if want == Rep::I64 && (seen == Some(Rep::I64) || !open) {
            return None;
        }
        Some(if open && seen.is_none() && !self.settling { have } else { Rep::I64 })
    }

    // ---- registers ----

    fn at(st: &St, r: usize) -> R<V> {
        st.r.get(r).copied().ok_or(Reject::Unsupported)
    }

    fn read(&mut self, st: &St, r: usize, rep: Rep) -> R<V> {
        let v = Self::at(st, r)?;
        Ok(self.as_rep(v, rep))
    }

    /// Puts `v` in register `r`; a comparison's flag as 0 / 1.
    fn put(&mut self, st: &mut St, r: usize, v: V) -> R<()> {
        let v = if self.g.rep(v) == Rep::Bool { self.emit(Op::Cast(v), Rep::I32) } else { v };
        *st.r.get_mut(r).ok_or(Reject::Unsupported)? = v;
        Ok(())
    }

    /// Whether the `i32` in register `r` is not 0.
    fn flag(&mut self, st: &St, r: usize) -> R<V> {
        let v = self.read(st, r, Rep::I32)?;
        if let Op::Cast(x) = *self.g.op(v)
            && self.g.rep(x) == Rep::Bool
        {
            return Ok(x);
        }
        let zero = self.bits(Rep::I32, 0);
        self.scalar(Bc::Sne32, v, Some(zero))
    }

    // ---- control ----

    /// Ends the block on `c`: the blocks to continue in when it is set and when it is not.
    fn fork(&mut self, c: V) -> R<(B, B)> {
        let yes = self.g.add_block();
        let no = self.leave_if(c, yes)?;
        Ok((yes, no))
    }

    /// Goes to `out` when `c` is set and on in a new block, which it returns, when not.
    fn leave_if(&mut self, c: V, out: B) -> R<B> {
        let b = self.cur.ok_or(Reject::Unsupported)?;
        let stay = self.g.add_block();
        self.g.push(b, Op::Branch(c, out, stay), Rep::None);
        for t in [out, stay] {
            self.g.blocks[t as usize].preds.push(b);
        }
        self.cur = Some(stay);
        Ok(stay)
    }

    /// The block that traps with `code`.
    fn trap_block(&mut self, code: u64) -> B {
        if let Some(&b) = self.traps.get(&(code, self.trapped)) {
            return b;
        }
        let b = self.g.add_block();
        self.g.blocks[b as usize].cold = true;
        self.g.push(b, Op::Charge(self.trapped), Rep::None);
        for (off, k) in [(WasmCtx::TRAP, code), (WasmCtx::STATUS, WasmCtx::TRAPPED)] {
            let v = self.g.push(b, Op::Bits(k), Rep::I64);
            self.g.push(b, Op::Store(Access::word(), self.ctx, off, v), Rep::None);
        }
        let s = self.g.push(b, Op::Bits(WasmCtx::TRAPPED), Rep::I64);
        self.g.push(b, Op::Exit(s), Rep::None);
        self.traps.insert((code, self.trapped), b);
        b
    }

    fn trap_if(&mut self, c: V, code: u64) -> R<()> {
        let t = self.trap_block(code);
        self.leave_if(c, t).map(|_| ())
    }

    pub(super) fn wasm_trap(&mut self, code: u64) {
        let t = self.trap_block(code);
        let from = self.jump(t);
        self.g.blocks[t as usize].preds.push(from);
    }

    fn exit(&mut self, status: V) {
        self.emit(Op::Exit(status), Rep::None);
        self.cur = None;
    }

    fn returned(&mut self) {
        let s = self.bits(Rep::I64, WasmCtx::RETURNED);
        self.exit(s);
    }

    /// Leaves with the status of a callback unless it returned.
    fn check(&mut self, st: &St, status: V) -> R<()> {
        let ok = self.bits(Rep::I64, WasmCtx::RETURNED);
        let bad = self.scalar(Bc::Sne64, status, Some(ok))?;
        let out = self.g.add_block();
        self.g.blocks[out as usize].cold = true;
        self.g.push(out, Op::Charge(st.owed), Rep::None);
        self.g.push(out, Op::Exit(status), Rep::None);
        self.leave_if(bad, out).map(|_| ())
    }

    /// The edges of a jump table: the last run that starts at or below `x` (unsigned) says where to go. Each target has
    /// one edge, however many runs go there.
    pub(super) fn wasm_switch(&mut self, act: &mut Act<'e>, ri: usize, reg: &Region, pc: usize, x: V, runs: &[(u32, usize)], st: &St) -> R<()> {
        let mut leaves: BTreeMap<usize, B> = BTreeMap::new();
        for &(_, t) in runs {
            leaves.entry(t).or_insert_with(|| self.g.add_block());
        }
        let from = self.cur.ok_or(Reject::Unsupported)?;
        let first = self.search(x, runs, &leaves)?;
        self.g.push(from, Op::Jump(first), Rep::None);
        self.g.blocks[first as usize].preds.push(from);
        for (t, leaf) in leaves {
            self.cur = Some(leaf);
            self.edge(act, ri, reg, pc, t, st.clone(), t <= pc);
        }
        Ok(())
    }

    /// A jump on `x` through the table `cases`, whose `runs` of equal targets end with what is past it: by comparing `x`
    /// with the runs, or, when they are many for few targets, by loading its entry and comparing that.
    fn table(&mut self, x: V, cases: &[u32], runs: Vec<(u32, usize)>, pc: usize) -> R<Flow> {
        let entries: BTreeSet<u32> = cases.iter().copied().chain([u32::MAX]).collect();
        if runs.len() <= SEARCHED.max(2 * entries.len()) {
            return Ok(Flow::Switch(x, runs));
        }
        let len = self.bits(Rep::I32, cases.len() as u64);
        let inside = self.scalar(Bc::SltU, x, Some(len))?;
        let zero = self.bits(Rep::I32, 0);
        let i = self.emit(Op::Select(inside, x, zero), Rep::I32);
        let i = self.as_rep(i, Rep::I64);
        let two = self.bits(Rep::I64, 2);
        let off = self.scalar(Bc::Shl64, i, Some(two))?;
        // The code owns the table and outlives the machine code made from it.
        let base = self.bits(Rep::I64, cases.as_ptr() as usize as u64);
        let at = self.scalar(Bc::Add64, base, Some(off))?;
        let entry = self.load_at(Access::whole(Rep::I32), at, 0);
        let past = self.bits(Rep::I32, u64::from(u32::MAX));
        let key = self.emit(Op::Select(inside, entry, past), Rep::I32);
        let runs = entries.into_iter().map(|o| (o, if o == u32::MAX { pc + 1 } else { Cfg::at(pc, i64::from(o)) })).collect();
        Ok(Flow::Switch(key, runs))
    }

    /// The block that finds the run of `x` among `runs` by halves.
    fn search(&mut self, x: V, runs: &[(u32, usize)], leaves: &BTreeMap<usize, B>) -> R<B> {
        if let [(_, t)] = runs {
            return leaves.get(t).copied().ok_or(Reject::Unsupported);
        }
        let (low, high) = runs.split_at(runs.len() / 2);
        let from = high.first().ok_or(Reject::Unsupported)?.0;
        let b = self.g.add_block();
        let sides = [self.search(x, low, leaves)?, self.search(x, high, leaves)?];
        self.cur = Some(b);
        let k = self.bits(Rep::I32, u64::from(from));
        let below = self.scalar(Bc::SltU, x, Some(k))?;
        self.g.push(b, Op::Branch(below, sides[0], sides[1]), Rep::None);
        for side in sides {
            self.g.blocks[side as usize].preds.push(b);
        }
        Ok(b)
    }

    // ---- entries ----

    /// The entry block and the walk. A call has the parameter words in `io`, the first of them also in registers;
    /// OSR has every register in `io` and `WasmCtx::osr` names the loop header to enter at.
    pub(super) fn run_wasm(&mut self, f: &'e Wasm<'e>) -> R<()> {
        let unit = Unit::Wasm(f);
        let cfg = self.cfg(unit);
        if !cfg.ok {
            return Err(Reject::Unsupported);
        }
        let entry = self.g.add_block();
        self.cur = Some(entry);
        self.g.entry_regs = 2 + WasmCtx::PARAMS;
        self.g.file = f.n + 2;
        self.undef = self.bits(Rep::I64, 0);
        self.ctx = self.emit(Op::Param(0), Rep::I64);
        self.io = self.emit(Op::Param(1), Rep::I64);
        let mut st = St { r: alloc::vec![self.undef; cfg.regs], base: 0, heap: Heap::default(), owed: 0, at: usize::MAX };
        self.reload(f, &mut st)?;
        let last = f.len() - 1;
        let mut act = self.activation(unit, 0, false, None, 0, alloc::vec![Region { start: 0, end: last, peel: None }]);
        match self.kind {
            Kind::Osr(_) => {
                let resume = self.context(WasmCtx::OSR);
                let headers: BTreeSet<usize> = cfg.loops.iter().map(|&(h, _)| h).collect();
                for h in headers {
                    let k = self.bits(Rep::I64, h as u64);
                    let here = self.scalar(Bc::Seq64, resume, Some(k))?;
                    let (go, next) = self.fork(here)?;
                    self.cur = Some(go);
                    let mut st = st.clone();
                    for r in (0..f.n).filter(|&r| cfg.live[h].get(r)) {
                        self.incoming(&mut st, r)?;
                    }
                    let from = self.jump(u32::MAX);
                    act.edges.entry((0, cfg.block_of[h])).or_default().push((from, st));
                    self.cur = Some(next);
                }
                self.wasm_trap(WasmCtx::UNSUPPORTED);
            }
            _ => {
                for r in 0..usize::try_from(f.f.params).unwrap_or(0) {
                    if r < WasmCtx::PARAMS {
                        let i = u32::try_from(2 + r).map_err(|_| Reject::Unsupported)?;
                        let v = self.emit(Op::Param(i), Rep::I64);
                        self.soft.insert(v);
                        self.put(&mut st, r, v)?;
                    } else {
                        self.incoming(&mut st, r)?;
                    }
                }
                self.wasm_poll(f, &mut st, &cfg.live[0])?;
                let from = self.jump(u32::MAX);
                act.edges.entry((0, 0)).or_default().push((from, st));
            }
        }
        let _ = self.walk(&mut act);
        if self.refused { Err(Reject::Unsupported) } else { Ok(()) }
    }

    /// Register `r` from `io`.
    fn incoming(&mut self, st: &mut St, r: usize) -> R<()> {
        let v = self.load_at(Access::word(), self.io, Self::word_at(r)?);
        self.soft.insert(v);
        self.put(st, r, v)
    }

    /// Defines the builder's own registers from the context.
    fn reload(&mut self, f: &Wasm<'_>, st: &mut St) -> R<()> {
        if f.f.memory64.is_some() {
            let base = self.context(WasmCtx::MEM_BASE);
            self.put(st, f.mem_base(), base)?;
            let len = self.context(WasmCtx::MEM_LEN);
            self.put(st, f.mem_len(), len)?;
        }
        if f.cells.is_empty() {
            return Ok(());
        }
        let table = self.context(WasmCtx::GLOBALS);
        for &g in &f.cells {
            let (Some((address, value)), Some(rep)) = (f.cell(g), f.numeric(g)) else { return Err(Reject::Unsupported) };
            let at = usize::try_from(g).map_err(|_| Reject::Unsupported)?;
            let p = self.load_at(Access::word(), table, Self::word_at(at)?);
            self.put(st, address, p)?;
            let v = self.load_at(Access::whole(rep), p, 0);
            self.put(st, value, v)?;
        }
        Ok(())
    }

    /// Asks the runtime when the budget is spent, which stops for another thread: at every loop header and on entry. What answers may do anything, so the builder's
    /// registers are defined again on that way.
    pub(super) fn wasm_poll(&mut self, f: &Wasm<'_>, st: &mut St, live: &Bits) -> R<()> {
        let left = self.emit(Op::Budget, Rep::I64);
        let none = self.bits(Rep::I64, 0);
        let halt = self.scalar(Bc::Sle64, left, Some(none))?;
        let from = self.cur.ok_or(Reject::Unsupported)?;
        let slow = self.g.add_block();
        self.g.blocks[slow as usize].cold = true;
        let go = self.leave_if(halt, slow)?;
        self.cur = Some(slow);
        let s = self.callback(f.f.poll, alloc::vec![self.ctx]);
        self.check(st, s)?;
        let mut after = st.clone();
        self.reload(f, &mut after)?;
        let back = self.jump(go);
        self.g.blocks[go as usize].preds.push(back);
        debug_assert_eq!(self.g.blocks[go as usize].preds, [from, back]);
        self.cur = Some(go);
        for r in (f.n..f.registers()).filter(|&r| live.get(r)) {
            let (old, new) = (Self::at(st, r)?, Self::at(&after, r)?);
            let rep = self.g.rep(new);
            if self.g.rep(old) != rep {
                return Err(Reject::Unsupported);
            }
            st.r[r] = self.g.push_phi(go, alloc::vec![old, new], rep);
        }
        Ok(())
    }

    // ---- instructions ----

    pub(super) fn wasm_insn(&mut self, f: &'e Wasm<'e>, st: &mut St, pc: usize, w: Insn) -> R<Flow> {
        let op = w.op().ok_or(Reject::Unsupported)?;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let target = Cfg::at(pc, i64::from(w.off()));
        match op {
            Bc::Mov => {
                let v = Self::at(st, a)?;
                self.put(st, d, v)?;
            }
            Bc::LoadInt32 => {
                let v = self.bits(Rep::I32, u64::from(w.imm32()));
                self.put(st, d, v)?;
            }
            Bc::LoadInt64 => {
                let v = self.bits(Rep::I64, i64::from(w.imm32().cast_signed()).cast_unsigned());
                self.put(st, d, v)?;
            }
            Bc::LoadBits => {
                let k = usize::try_from(w.imm32()).map_err(|_| Reject::Unsupported)?;
                let Some(&Constant::Bits(bits)) = f.constant(k) else { return Err(Reject::Unsupported) };
                let v = self.bits(Rep::I64, bits);
                self.put(st, d, v)?;
            }
            Bc::RefNull => {
                let v = self.bits(Rep::I64, 0);
                self.put(st, d, v)?;
            }
            Bc::Select => {
                let c = self.flag(st, d)?;
                let vals = [Self::at(st, a)?, Self::at(st, b)?];
                let rep = self.wasm_rep(&vals, None);
                let (x, y) = (self.as_rep(vals[0], rep), self.as_rep(vals[1], rep));
                let v = self.emit(Op::Select(c, x, y), rep);
                self.wasm_phi(v, &vals);
                self.put(st, d, v)?;
            }
            Bc::Jump => return Ok(Flow::Jump(target)),
            Bc::JumpLong => return Ok(Flow::Jump(Cfg::at(pc, i64::from(w.imm32().cast_signed())))),
            Bc::JumpIfZero | Bc::JumpIfNonZero => {
                let c = self.flag(st, a)?;
                return Ok(Flow::Branch(c, target, op == Bc::JumpIfNonZero));
            }
            Bc::BrOnNull | Bc::BrOnNonNull => {
                let v = self.read(st, a, Rep::I64)?;
                let c = self.scalar(Bc::RefIsNull, v, None)?;
                return Ok(Flow::Branch(c, target, op == Bc::BrOnNull));
            }
            Bc::JumpTable32 => {
                let Some(Constant::JumpTable(cases)) = f.constant(b) else { return Err(Reject::Unsupported) };
                let x = self.read(st, a, Rep::I32)?;
                let mut runs: Vec<(u32, usize)> = Vec::new();
                // Past the table it falls through.
                for (k, &o) in cases.iter().chain([&u32::MAX]).enumerate() {
                    let t = if o == u32::MAX { pc + 1 } else { Cfg::at(pc, i64::from(o)) };
                    if runs.last().is_none_or(|&(_, last)| last != t) {
                        runs.push((u32::try_from(k).map_err(|_| Reject::Unsupported)?, t));
                    }
                }
                return self.table(x, cases, runs, pc);
            }
            Bc::ReturnN => {
                for i in 0..b {
                    let v = self.read(st, a + i, Rep::I64)?;
                    self.store_word(self.io, Self::word_at(i)?, v);
                }
                self.charge(st);
                self.returned();
                return Ok(Flow::End);
            }
            Bc::Unreachable => {
                self.wasm_trap(0);
                return Ok(Flow::End);
            }
            Bc::GlobalGet => self.global_get(f, st, d, w.imm32())?,
            Bc::GlobalSet => self.global_set(f, st, d, w.imm32())?,
            Bc::CallFunction | Bc::CallIndirect | Bc::CallRef => self.wasm_call(f, st, op, w)?,
            Bc::ReturnCall | Bc::ReturnCallIndirect | Bc::ReturnCallRef => {
                self.step(f, st, pc)?;
                for i in 0..usize::try_from(f.f.results).unwrap_or(0) {
                    let p = self.file(i)?;
                    let v = self.load_at(Access::word(), p, 0);
                    self.store_word(self.io, Self::word_at(i)?, v);
                }
                self.charge(st);
                self.returned();
                return Ok(Flow::End);
            }
            _ => {
                if let Some((access, store)) = f.access(op) {
                    let v = if store { Some(self.read(st, d, access.rep)?) } else { None };
                    let (p, off) = self.address(f, st, a, w.b(), access.bytes)?;
                    match v {
                        Some(v) => {
                            self.emit(Op::Store(access, p, off, v), Rep::None);
                        }
                        None => {
                            let v = self.load_at(access, p, off);
                            self.put(st, d, v)?;
                        }
                    }
                } else if let Some((from, _)) = scalar(op) {
                    let [_, q, r] = op.spec().args();
                    if q != Arg::Reg {
                        return Err(Reject::Unsupported);
                    }
                    let x = self.read(st, a, from)?;
                    let y = if r == Arg::Reg { Some(self.read(st, b, from)?) } else { None };
                    let v = self.compute(op, from, x, y)?;
                    self.put(st, d, v)?;
                } else if op.spec().fmt() == Fmt::B {
                    return Err(Reject::Unsupported);
                } else {
                    self.step(f, st, pc)?;
                    if !Cfg::falls(op) {
                        self.charge(st);
                        let s = self.context(WasmCtx::STATUS);
                        self.exit(s);
                        return Ok(Flow::End);
                    }
                }
            }
        }
        Ok(Flow::Next)
    }

    /// A scalar instruction, after the checks of one that traps.
    fn compute(&mut self, op: Bc, from: Rep, a: V, b: Option<V>) -> R<V> {
        match op {
            Bc::RefAsNonNull => {
                let null = self.scalar(Bc::RefIsNull, a, None)?;
                self.trap_if(null, NULL_REFERENCE)?;
                Ok(a)
            }
            Bc::I32ReinterpretF32 | Bc::F32ReinterpretI32 | Bc::I64ReinterpretF64 | Bc::F64ReinterpretI64 | Bc::WrapI64 | Bc::ExtendI32U => {
                let (_, to) = scalar(op).ok_or(Reject::Unsupported)?;
                Ok(self.as_rep(a, to))
            }
            Bc::DivS | Bc::DivU | Bc::RemS | Bc::RemU | Bc::DivS64 | Bc::DivU64 | Bc::RemS64 | Bc::RemU64 => {
                let b = b.ok_or(Reject::Unsupported)?;
                self.divide(op, from, a, b)
            }
            Bc::I32SConvertF32 | Bc::I32UConvertF32 | Bc::I32SConvertF64 | Bc::I32UConvertF64 | Bc::I64SConvertF32 | Bc::I64UConvertF32 | Bc::I64SConvertF64 | Bc::I64UConvertF64 => {
                self.convertible(op, from, a)?;
                self.scalar(op, a, None)
            }
            _ => self.scalar(op, a, b),
        }
    }

    fn divide(&mut self, op: Bc, rep: Rep, a: V, b: V) -> R<V> {
        let wide = rep == Rep::I64;
        let known = self.known_bits(b);
        if known.is_none_or(|k| k == 0) {
            let zero = self.scalar(if wide { Bc::Eqz64 } else { Bc::Eqz }, b, None)?;
            self.trap_if(zero, DIVIDE_BY_ZERO)?;
        }
        let signed = matches!(op, Bc::DivS | Bc::DivS64 | Bc::RemS | Bc::RemS64);
        // A known divisor other than -1 cannot overflow.
        if !signed || known.is_some_and(|k| k != Self::narrow(rep, u64::MAX)) {
            return self.scalar(op, a, Some(b));
        }
        let eq = if wide { Bc::Seq64 } else { Bc::Seq32 };
        let minus_one = self.bits(rep, u64::MAX);
        let minus = self.scalar(eq, b, Some(minus_one))?;
        if matches!(op, Bc::RemS | Bc::RemS64) {
            // `x rem -1` is 0, as `x rem 1` is, which does not overflow.
            let one = self.bits(rep, 1);
            let b = self.emit(Op::Select(minus, one, b), rep);
            return self.scalar(op, a, Some(b));
        }
        let min = self.bits(rep, if wide { 1 << 63 } else { 1 << 31 });
        let least = self.scalar(eq, a, Some(min))?;
        let over = self.emit(Op::Scalar(Bc::And32, minus, Some(least)), Rep::Bool);
        self.trap_if(over, OVERFLOW)?;
        self.scalar(op, a, Some(b))
    }

    /// Traps unless the float `x` truncates to a value of the integer type `op` converts to.
    fn convertible(&mut self, op: Bc, from: Rep, x: V) -> R<()> {
        let (_, to) = scalar(op).ok_or(Reject::Unsupported)?;
        let signed = matches!(op, Bc::I32SConvertF32 | Bc::I32SConvertF64 | Bc::I64SConvertF32 | Bc::I64SConvertF64);
        let width = if to == Rep::I32 { 32 } else { 64 };
        // What fits is strictly between `low` and `high`: both are exact in either float type.
        let high = 2f64.powi(if signed { width - 1 } else { width });
        let min = if signed { -high } else { 0.0 };
        let single = from == Rep::F32;
        // The largest float whose truncation is below `min`: `min - 1` when the type holds it.
        let low = if single {
            let m = min as f32;
            f64::from(if m - 1.0 == m { m.next_down() } else { m - 1.0 })
        } else if min - 1.0 == min {
            min.next_down()
        } else {
            min - 1.0
        };
        let bits = |v: f64| if single { u64::from((v as f32).to_bits()) } else { v.to_bits() };
        let [ne, le, ge] = if single { [Bc::F32Ne, Bc::F32Le, Bc::F32Ge] } else { [Bc::FNe, Bc::FLe, Bc::FGe] };
        let nan = self.scalar(ne, x, Some(x))?;
        self.trap_if(nan, INVALID_CONVERSION)?;
        let (low, high) = (self.bits(from, bits(low)), self.bits(from, bits(high)));
        let under = self.scalar(le, x, Some(low))?;
        let over = self.scalar(ge, x, Some(high))?;
        let out = self.emit(Op::Scalar(Bc::Or32, under, Some(over)), Rep::Bool);
        self.trap_if(out, OVERFLOW)
    }

    // ---- memory ----

    /// The base and offset of an access of `size` bytes at `[a + offset]`, bounds checked.
    fn address(&mut self, f: &Wasm<'_>, st: &mut St, a: usize, offset: u16, size: u8) -> R<(V, i32)> {
        let len = Self::at(st, f.mem_len())?;
        let base = Self::at(st, f.mem_base())?;
        if f.f.memory64 == Some(true) {
            // The sums may overflow.
            let i = self.read(st, a, Rep::I64)?;
            let off = self.bits(Rep::I64, u64::from(offset));
            let at = self.scalar(Bc::Add64, i, Some(off))?;
            let wraps = self.scalar(Bc::SltU64, at, Some(i))?;
            self.trap_if(wraps, WasmCtx::OUT_OF_BOUNDS)?;
            let n = self.bits(Rep::I64, u64::from(size));
            let end = self.scalar(Bc::Add64, at, Some(n))?;
            let wraps = self.scalar(Bc::SltU64, end, Some(at))?;
            self.trap_if(wraps, WasmCtx::OUT_OF_BOUNDS)?;
            let out = self.scalar(Bc::SgtU64, end, Some(len))?;
            self.trap_if(out, WasmCtx::OUT_OF_BOUNDS)?;
            return Ok((self.scalar(Bc::Add64, base, Some(at))?, 0));
        }
        // A 32-bit index: `index + offset + size` cannot overflow and the length is below 2^63, so
        // `index > length - (offset + size)` (signed) is the check. The memory never shrinks: once is enough.
        let index = Self::at(st, a)?;
        let i = self.as_rep(index, Rep::I32);
        let i = self.as_rep(i, Rep::I64);
        let reach = u64::from(offset) + u64::from(size);
        if !st.heap.known.iter().any(|k| matches!(k, Fact::Within(x, to) if *x == index && *to >= reach)) {
            let k = self.bits(Rep::I64, reach);
            let limit = self.scalar(Bc::Sub64, len, Some(k))?;
            let out = self.scalar(Bc::Sgt64, i, Some(limit))?;
            self.trap_if(out, WasmCtx::OUT_OF_BOUNDS)?;
            st.heap.known.retain(|k| !matches!(k, Fact::Within(x, _) if *x == index));
            if st.heap.known.len() >= CHECKS {
                st.heap.known.remove(0);
            }
            st.heap.known.push(Fact::Within(index, reach));
        }
        Ok((self.scalar(Bc::Add64, base, Some(i))?, i32::from(offset)))
    }

    // ---- globals ----

    fn global_get(&mut self, f: &Wasm<'_>, st: &mut St, d: usize, g: u32) -> R<()> {
        if let Some((_, value)) = f.cell(g) {
            let v = Self::at(st, value)?;
            return self.put(st, d, v);
        }
        self.global_callback(f, d, g, false)?;
        self.unspill(st, f.span(g, d))
    }

    fn global_set(&mut self, f: &Wasm<'_>, st: &mut St, d: usize, g: u32) -> R<()> {
        let (Some((address, value)), Some(rep)) = (f.cell(g), f.numeric(g)) else {
            self.spill(st, f.span(g, d))?;
            return self.global_callback(f, d, g, true);
        };
        let v = self.read(st, d, rep)?;
        let p = Self::at(st, address)?;
        // The whole word: a narrower number is zero-extended in it.
        let word = self.as_rep(v, Rep::I64);
        self.store_word(p, 0, word);
        self.put(st, value, v)?;
        for (other, cached) in f.aliases(g).collect::<Vec<_>>() {
            let q = Self::at(st, other)?;
            let same = self.scalar(Bc::Seq64, q, Some(p))?;
            let old = Self::at(st, cached)?;
            let new = self.emit(Op::Select(same, v, old), rep);
            self.put(st, cached, new)?;
        }
        Ok(())
    }

    /// Moves a reference or a `v128` between global `g` and the register file at `d`.
    fn global_callback(&mut self, f: &Wasm<'_>, d: usize, g: u32, set: bool) -> R<()> {
        let index = self.bits(Rep::I64, u64::from(g));
        let regs = self.file(d)?;
        let set = self.bits(Rep::I64, u64::from(set));
        self.callback(f.f.global, alloc::vec![self.ctx, index, regs, set]);
        Ok(())
    }

    // ---- calls ----

    fn callback(&mut self, address: u64, args: Vec<V>) -> V {
        let at = self.bits(Rep::I64, address);
        self.emit(Op::CallAddress(at, args), Rep::I64)
    }

    /// Writes registers to the register file.
    fn spill(&mut self, st: &St, rs: impl Iterator<Item = usize>) -> R<()> {
        for r in rs {
            let v = self.read(st, r, Rep::I64)?;
            let p = self.file(r)?;
            self.store_word(p, 0, v);
        }
        Ok(())
    }

    /// Reads registers back from the register file; those nothing reads later leave no code.
    fn unspill(&mut self, st: &mut St, rs: impl Iterator<Item = usize>) -> R<()> {
        for r in rs {
            let p = self.file(r)?;
            let v = self.load_at(Access::word(), p, 0);
            self.put(st, r, v)?;
        }
        Ok(())
    }

    /// Hands instruction `pc` to the interpreter over the register file.
    fn step(&mut self, f: &Wasm<'_>, st: &mut St, pc: usize) -> R<()> {
        self.spill(st, 0..f.n)?;
        let k = self.bits(Rep::I64, pc as u64);
        let regs = self.file(0)?;
        let code = self.bits(Rep::I64, f.f.this);
        let s = self.callback(f.f.step, alloc::vec![self.ctx, k, regs, code]);
        self.check(st, s)?;
        self.reload(f, st)?;
        self.unspill(st, 0..f.n)
    }

    fn wasm_call(&mut self, f: &Wasm<'_>, st: &mut St, op: Bc, w: Insn) -> R<()> {
        let (from, to) = Wasm::window(op, w).ok_or(Reject::Unsupported)?;
        let s = if op == Bc::CallFunction {
            self.call_function(f, st, u64::from(w.d()), from, to)?
        } else {
            let (address, what) = match f.constant(usize::from(w.d())) {
                Some(&Constant::Indirect { table, ty }) if op == Bc::CallIndirect => (f.f.indirect, (u64::from(table) << 32) | u64::from(ty)),
                _ if op == Bc::CallRef => (f.f.call_ref, 0),
                _ => return Err(Reject::Unsupported),
            };
            self.spill(st, from..to)?;
            let what = self.bits(Rep::I64, what);
            let callee = self.read(st, to - 1, Rep::I64)?;
            let args = self.file(from)?;
            self.callback(address, alloc::vec![self.ctx, what, callee, args])
        };
        self.check(st, s)?;
        self.reload(f, st)?;
        // What lies above the window belongs to the callee; the results are at its start.
        self.unspill(st, from..f.n)
    }

    /// A call of function `index` through `call`, the arguments in the register file.
    fn call_out(&mut self, f: &Wasm<'_>, st: &St, index: u64, from: usize, to: usize) -> R<V> {
        self.spill(st, from..to)?;
        let i = self.bits(Rep::I64, index);
        let args = self.file(from)?;
        Ok(self.callback(f.f.call, alloc::vec![self.ctx, i, args]))
    }

    /// A call to function `index` with the argument words in registers `from..to`: straight into its machine code
    /// when it is this module's, has some and the native stack is above `WasmCtx::limit`; else through `call`.
    fn call_function(&mut self, f: &Wasm<'_>, st: &St, index: u64, from: usize, to: usize) -> R<V> {
        let Some(local) = index.checked_sub(u64::from(f.f.imports)) else { return self.call_out(f, st, index, from, to) };
        let cell = self.bits(Rep::I64, f.f.entries + local * 8);
        let entry = self.load_at(Access::word(), cell, 0);
        let slow = self.g.add_block();
        self.g.blocks[slow as usize].cold = true;
        let none = self.scalar(Bc::Eqz64, entry, None)?;
        self.leave_if(none, slow)?;
        let limit = self.context(WasmCtx::LIMIT);
        let here = self.file(0)?;
        let deep = self.scalar(Bc::SltU64, here, Some(limit))?;
        self.leave_if(deep, slow)?;
        self.spill(st, from + WasmCtx::PARAMS..to)?;
        let mut args = alloc::vec![self.ctx, self.file(from)?];
        // The callee reads no more parameter registers than the window has words.
        for r in from..to.min(from + WasmCtx::PARAMS) {
            args.push(self.read(st, r, Rep::I64)?);
        }
        let fast = self.emit(Op::CallAddress(entry, args), Rep::I64);
        let join = self.g.add_block();
        let p = self.jump(join);
        self.cur = Some(slow);
        let out = self.call_out(f, st, index, from, to)?;
        let q = self.jump(join);
        self.g.blocks[join as usize].preds.extend([p, q]);
        self.cur = Some(join);
        Ok(self.g.push_phi(join, alloc::vec![fast, out], Rep::I64))
    }
}
