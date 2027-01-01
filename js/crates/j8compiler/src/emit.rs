//! Emitting the instruction set (Discussion #153): registers in the function's window, labels, the constant
//! pool, handlers and source positions. The compiler decides where every value goes; this only encodes.
//!
//! Branches are emitted with 16-bit offsets. A function whose forward branches outgrow them is compiled again in
//! long mode, where every branch reaches its target through `jl` (`Emitter::finish` reports the overflow).

use alloc::boxed::Box;
use alloc::vec::Vec;
use std::collections::HashMap;

use j8bytecode::{CatchPrediction, Code, Constant, DebugTable, HandlerEntry, Insn, LocalVariable, Op, SourcePosition, Table};

/// A register: an offset in the function's window. `r0` is the callee, `r1` the receiver, `r2…` the parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reg(pub u16);

impl Reg {
    pub const CALLEE: Self = Self(0);
    pub const THIS: Self = Self(1);

    pub fn param(i: u16) -> Self {
        Self(2 + i)
    }

    /// Past the last there is any other: a function that needs more than there are is refused in the end.
    pub fn offset(self, n: u16) -> Self {
        Self(self.0.wrapping_add(n))
    }
}

/// A forward branch target.
#[derive(Default)]
pub struct Label {
    bound: Option<u32>,
    refs: Vec<u32>,
}

/// A backward branch target: the instruction index of a loop header.
#[derive(Clone, Copy)]
pub struct LoopHeader(u32);

/// A jump table in the pool: one `Constant::JumpTable` with an offset per case, from the dispatching instruction.
pub struct JumpTable {
    first: usize,
    size: u32,
    pub case_base: i32,
    from: u32,
}

/// Why a function has to be compiled again or cannot be compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    /// A forward branch is out of the 16-bit range: compile again in long mode.
    Branches,
    /// More than 65536 registers, or pool entries that instructions name with 16 bits.
    Limits,
}

/// A shared pool constant as a hash key, with [`Constant`]'s equality (numbers by bits).
#[derive(PartialEq, Eq, Hash)]
enum Shared {
    Number(u64),
    String(Box<str>),
    Utf16(Box<[u16]>),
    BigInt(Box<str>),
    Function(u32),
}

impl Shared {
    fn of(c: &Constant) -> Option<Self> {
        Some(match c {
            Constant::Number(x) => Self::Number(x.to_bits()),
            Constant::String(s) => Self::String((&**s).into()),
            Constant::Utf16(u) => Self::Utf16(u.clone()),
            Constant::BigInt(s) => Self::BigInt(s.clone()),
            Constant::Function(f) => Self::Function(*f),
            _ => return None,
        })
    }
}

pub struct Emitter {
    insns: Vec<Insn>,
    constants: Vec<Constant>,
    /// The constants from [`Self::FAR`] on, which instructions name with 32 bits: a function that holds a whole program can have hundreds of thousands.
    far: Vec<Constant>,
    /// Where each shared constant is in the pool: dedup without scanning it (bundles put thousands of names in one
    /// function, and a linear scan per insert made compiling quadratic).
    shared: HashMap<Shared, usize, rustc_hash::FxBuildHasher>,
    handlers: Vec<HandlerEntry>,
    positions: Vec<SourcePosition>,
    latent: Option<u32>,
    statements: Vec<SourcePosition>,
    latent_statement: Option<u32>,
    latent_is_statement: bool,
    /// Whether the next instruction gets an entry among the positions whatever the one before has.
    latent_is_own: bool,
    variables: Vec<LocalVariable>,
    params: u16,
    locals: u32,
    next: u32,
    max: u32,
    unbound: usize,
    dead: bool,
    /// The last pc a label, loop header, case or handler was bound at: no instruction before it can be rewritten.
    joined: u32,
    long: bool,
    overflow: Option<Overflow>,
}

impl Emitter {
    /// The first place in the pool that 16 bits cannot name.
    const FAR: usize = 1 << 16;

    /// So many constants come before that place if either will do. The others are left for what has to be there.
    const EITHER: usize = if cfg!(feature = "far-constants") { 0 } else { Self::FAR - (1 << 13) };

    /// `params` declared parameters followed by `locals` local registers.
    pub fn new(params: u16, locals: u16, long: bool) -> Self {
        let first = 2 + u32::from(params) + u32::from(locals);
        Self {
            insns: Vec::new(),
            constants: Vec::new(),
            far: Vec::new(),
            shared: HashMap::default(),
            handlers: Vec::new(),
            positions: Vec::new(),
            latent: None,
            statements: Vec::new(),
            latent_statement: None,
            latent_is_statement: false,
            latent_is_own: false,
            variables: Vec::new(),
            params,
            locals: first,
            next: first,
            max: first,
            unbound: 0,
            dead: false,
            joined: 0,
            long,
            overflow: None,
        }
    }

    /// The finished code, or why it has to be compiled again.
    pub fn finish(mut self) -> Result<Code, Overflow> {
        debug_assert_eq!(self.unbound, 0, "every label is bound");
        if let Some(o) = self.overflow {
            return Err(o);
        }
        // What a setter returns goes to a register that nobody reads: see `Code::unread`.
        let sets = self.insns.iter().any(|w| matches!(w.op(), Some(Op::SetNamed | Op::SetNamedSloppy | Op::SetKeyed | Op::SetKeyedSloppy)));
        let registers = u16::try_from(self.max + u32::from(sets)).map_err(|_| Overflow::Limits)?;
        if !self.far.is_empty() {
            self.constants.resize(Self::FAR, Constant::Number(0.0));
            self.constants.append(&mut self.far);
        }
        let debug = (!self.statements.is_empty() || !self.variables.is_empty()).then(|| Box::new(DebugTable { statements: self.statements, locals: self.variables }));
        Ok(Code { insns: self.insns.into(), constants: self.constants.into(), handlers: self.handlers.into(), positions: self.positions.into(), debug, params: self.params, registers, kinds: Table::default(), digest: std::sync::OnceLock::new() })
    }

    /// The index of the next instruction.
    pub fn pc(&self) -> u32 {
        u32::try_from(self.insns.len()).unwrap_or(u32::MAX)
    }

    pub fn reachable(&self) -> bool {
        !self.dead
    }

    fn push(&mut self, w: Insn) -> u32 {
        let pc = self.pc();
        if self.dead {
            return pc;
        }
        if let Some(source) = self.latent_statement.take() {
            self.statements.push(SourcePosition { offset: pc, source });
        }
        if let Some(source) = self.latent.take()
            && (self.latent_is_own || self.positions.last().is_none_or(|last| last.source != source))
        {
            self.positions.push(SourcePosition { offset: pc, source });
        }
        (self.latent_is_statement, self.latent_is_own) = (false, false);
        self.insns.push(w);
        let op = w.op().expect("emitted from Op");
        self.dead = matches!(
            op,
            Op::Jump
                | Op::JumpLong
                | Op::Return
                | Op::ReturnN
                | Op::Throw
                | Op::ReThrow
                | Op::ThrowTag
                | Op::ThrowRef
                | Op::Unreachable
                | Op::Abort
                | Op::ReturnCall
                | Op::ReturnCallIndirect
                | Op::ReturnCallRef
        );
        pc
    }

    // ---- registers ----

    /// A temporary register, released with `release_to(mark)`.
    pub fn temp(&mut self) -> Reg {
        self.temps(1)
    }

    /// `n` consecutive temporaries (a call's or a range instruction's `base…`).
    pub fn temps(&mut self, n: u16) -> Reg {
        let r = self.next;
        self.next += u32::from(n);
        self.max = self.max.max(self.next);
        if self.next > u32::from(u16::MAX) {
            self.overflow = Some(Overflow::Limits);
        }
        Reg(u16::try_from(r).unwrap_or(u16::MAX))
    }

    pub fn mark(&self) -> u32 {
        self.next
    }

    pub fn release_to(&mut self, mark: u32) {
        debug_assert!(self.overflow.is_some() || (mark >= self.locals && mark <= self.next));
        self.next = mark;
    }

    // ---- the pool ----

    fn index(&mut self, i: usize) -> u16 {
        u16::try_from(i).unwrap_or_else(|_| {
            self.overflow = Some(Overflow::Limits);
            u16::MAX
        })
    }

    pub fn constant_at(&self, k: u16) -> Option<&Constant> {
        self.constants.get(usize::from(k))
    }

    /// The place of `c` in the pool, for an instruction that names it with 32 bits.
    pub fn constant(&mut self, c: Constant) -> u32 {
        let key = Shared::of(&c);
        if let Some(&i) = key.as_ref().and_then(|key| self.shared.get(key)) {
            return u32::try_from(i).unwrap_or(u32::MAX);
        }
        let i = if self.constants.len() < Self::EITHER {
            self.constants.push(c);
            self.constants.len() - 1
        } else {
            self.far.push(c);
            Self::FAR + self.far.len() - 1
        };
        if let Some(key) = key {
            self.shared.insert(key, i);
        }
        u32::try_from(i).unwrap_or(u32::MAX)
    }

    /// The place of `c` in the pool, for an instruction that has only 16 bits for it.
    pub fn near(&mut self, c: Constant) -> u16 {
        let key = Shared::of(&c);
        if let Some(&i) = key.as_ref().and_then(|key| self.shared.get(key)).filter(|&&i| i < Self::FAR) {
            return self.index(i);
        }
        self.constants.push(c);
        let i = self.constants.len() - 1;
        if let Some(key) = key {
            self.shared.insert(key, i);
        }
        self.index(i)
    }

    pub fn name(&mut self, s: &str) -> u32 {
        self.constant(Constant::String(s.into()))
    }

    /// `d = ` the constant `k`, ahead of the instruction that it is for: the place in the source is that one's.
    pub fn operand(&mut self, d: Reg, k: u32) {
        let latent = (self.latent.take(), self.latent_is_statement, self.latent_is_own);
        self.wide(Op::LoadConst, d, k);
        (self.latent, self.latent_is_statement, self.latent_is_own) = latent;
    }

    // ---- instructions ----

    /// `R` / `I`: `op d, a, b`.
    pub fn op(&mut self, op: Op, d: Reg, a: Reg, b: u16) -> u32 {
        self.push(Insn::dab(op, d.0, a.0, b))
    }

    /// As [`Self::op`], with a private name in the register that has the key.
    pub fn op_private(&mut self, op: Op, d: Reg, a: Reg, b: Reg) -> u32 {
        self.push(Insn::dab(op, d.0, a.0, b.0).with_private())
    }

    /// `R` / `I` with raw field values.
    pub fn op3(&mut self, op: Op, d: u16, a: u16, b: u16) -> u32 {
        self.push(Insn::dab(op, d, a, b))
    }

    /// `U`: `op d, imm32`.
    pub fn wide(&mut self, op: Op, d: Reg, imm: u32) -> u32 {
        self.push(Insn::wide(op, d.0, imm))
    }

    pub fn mov(&mut self, d: Reg, a: Reg) {
        if d != a {
            self.op(Op::Mov, d, a, 0);
        }
    }

    /// Makes the last instruction write `to` instead of `from`, when it only writes its `d` and nothing can jump
    /// between it and here; the caller guarantees `from` is dead. `false` when it cannot, and nothing changed.
    pub fn retarget(&mut self, from: Reg, to: Reg) -> bool {
        let pc = self.pc();
        if self.dead || pc == 0 || self.joined == pc {
            return false;
        }
        let w = self.insns[pc as usize - 1];
        let Some(op) = w.op() else { return false };
        if w.d() != from.0 || !Self::pure_output(op) {
            return false;
        }
        self.insns[pc as usize - 1] = Insn::dab(op, to.0, w.a(), w.b());
        true
    }

    /// Whether `d` is only the result of the operation: not one of its inputs, not a value it stores.
    fn pure_output(op: Op) -> bool {
        matches!(
            op,
            Op::Mov
                | Op::LoadInt
                | Op::LoadConst
                | Op::LoadUndefined
                | Op::LoadNull
                | Op::LoadTrue
                | Op::LoadFalse
                | Op::LoadHole
                | Op::Add
                | Op::Sub
                | Op::Mul
                | Op::And
                | Op::Or
                | Op::Xor
                | Op::Shl
                | Op::Sar
                | Op::Shr
                | Op::AddImm
                | Op::AndImm
                | Op::OrImm
                | Op::XorImm
                | Op::ShlImm
                | Op::SarImm
                | Op::ShrImm
                | Op::Neg
                | Op::Not
                | Op::Seq
                | Op::Sne
                | Op::Slt
                | Op::Sle
                | Op::Sgt
                | Op::Sge
                | Op::Div
                | Op::Mod
                | Op::Exp
                | Op::LooseEq
                | Op::TypeOf
                | Op::TestTypeOf
                | Op::TestNull
                | Op::TestUndefined
                | Op::TestUndetectable
                | Op::ToBoolean
                | Op::LogicalNot
                | Op::ToNumber
                | Op::ToNumeric
                | Op::ToString
                | Op::ToName
                | Op::ToObject
                | Op::GetNamed
                | Op::GetKeyed
                | Op::LoadGlobal
                | Op::LoadGlobalTypeof
                | Op::LoadLookup
                | Op::LoadLookupTypeof
                | Op::LoadModule
                | Op::LoadContext
                | Op::NewClosure
                | Op::NewObject
                | Op::NewObjectEmpty
                | Op::NewArray
                | Op::NewArrayEmpty
                | Op::NewRegExp
                | Op::GetTemplateObject
                | Op::In
                | Op::InstanceOf
                | Op::Call
                | Op::Construct
                | Op::CallSpread
                | Op::CallArguments
                | Op::ApplyArguments
                | Op::CallSpreadAmid
                | Op::ArgumentsLength
                | Op::ArgumentsAt
                | Op::ConstructSpread
                | Op::ConstructArguments
                | Op::DeleteStrict
                | Op::DeleteSloppy
                | Op::DeleteLookup
        )
    }

    // ---- branches ----

    /// `B`: `op a, b, label`.
    pub fn branch(&mut self, op: Op, a: u16, b: u16, label: &mut Label) {
        debug_assert!(label.bound.is_none(), "backward branches go through a LoopHeader");
        if self.dead {
            return;
        }
        if self.long {
            // jcc .+2 ; j .+2 ; jl label
            if op != Op::Jump {
                self.push(Insn::branch(op, a, b, 2));
                self.push(Insn::branch(Op::Jump, 0, 0, 2));
                self.dead = false;
            }
            let at = self.push(Insn::wide(Op::JumpLong, 0, 0));
            label.refs.push(at);
            // Code goes on here when the condition does not hold.
            self.dead = op == Op::Jump;
        } else {
            let at = self.push(Insn::branch(op, a, b, 0));
            label.refs.push(at);
        }
        self.unbound += 1;
    }

    pub fn jump(&mut self, label: &mut Label) {
        self.branch(Op::Jump, 0, 0, label);
    }

    pub fn bind(&mut self, label: &mut Label) {
        let target = self.pc();
        self.joined = target;
        label.bound = Some(target);
        if !label.refs.is_empty() {
            self.dead = false;
        }
        for at in core::mem::take(&mut label.refs) {
            self.patch(at, target);
            self.unbound -= 1;
        }
    }

    fn patch(&mut self, at: u32, target: u32) {
        let w = self.insns[at as usize];
        let delta = i64::from(target) - i64::from(at);
        let op = w.op().expect("a branch");
        self.insns[at as usize] = if op == Op::JumpLong {
            Insn::wide(op, w.d(), i32::try_from(delta).unwrap_or(i32::MAX).cast_unsigned())
        } else {
            let off = i16::try_from(delta).unwrap_or_else(|_| {
                self.overflow = Some(Overflow::Branches);
                0
            });
            Insn::branch(op, w.a(), w.b(), off)
        };
    }

    pub fn loop_header(&mut self) -> LoopHeader {
        self.dead = false;
        self.joined = self.pc();
        LoopHeader(self.pc())
    }

    /// A backward branch to `header`: `jloop`, or a `B` instruction like `loopinc`.
    pub fn branch_back(&mut self, op: Op, a: u16, b: u16, header: LoopHeader) {
        if self.dead {
            return;
        }
        let delta = i64::from(header.0) - i64::from(self.pc());
        match i16::try_from(delta) {
            Ok(off) => {
                self.push(Insn::branch(op, a, b, off));
            }
            Err(_) => {
                // op .+2 ; j .+2 ; jl header
                self.push(Insn::branch(op, a, b, 2));
                let ends = core::mem::replace(&mut self.dead, false);
                self.push(Insn::branch(Op::Jump, 0, 0, 2));
                self.dead = false;
                let delta = i64::from(header.0) - i64::from(self.pc());
                self.push(Insn::wide(Op::JumpLong, 0, i32::try_from(delta).unwrap_or(i32::MIN).cast_unsigned()));
                self.dead = ends;
            }
        }
    }

    /// A table of `size` cases dispatched from the next instruction.
    pub fn jump_table(&mut self, size: u32, case_base: i32) -> (JumpTable, u16) {
        let first = self.constants.len();
        self.constants.push(Constant::JumpTable(alloc::vec![u32::MAX; size as usize].into_boxed_slice()));
        let k = self.index(first);
        (JumpTable { first, size, case_base, from: self.pc() }, k)
    }

    pub fn bind_case(&mut self, table: &JumpTable, case: i32) {
        self.dead = false;
        self.joined = self.pc();
        let i = usize::try_from(case - table.case_base).expect("case in range");
        debug_assert!(i < table.size as usize);
        let at = self.pc() - table.from;
        let Constant::JumpTable(cases) = &mut self.constants[table.first] else { unreachable!("a jump table") };
        cases[i] = at;
    }

    // ---- handlers, positions, debug ----

    pub fn new_handler(&mut self, context: Reg, prediction: CatchPrediction) -> usize {
        self.handlers.push(HandlerEntry { start: 0, end: 0, handler: 0, context: i32::from(context.0), prediction });
        self.handlers.len() - 1
    }

    pub fn try_start(&mut self, handler: usize) {
        self.handlers[handler].start = self.pc();
    }

    pub fn try_end(&mut self, handler: usize) {
        self.handlers[handler].end = self.pc();
    }

    pub fn handler_target(&mut self, handler: usize) {
        self.dead = false;
        self.joined = self.pc();
        self.handlers[handler].handler = self.pc();
    }

    pub fn at(&mut self, pos: u32) {
        if !self.latent_is_statement {
            self.latent = Some(pos);
        }
    }

    /// As [`Self::at`] for an instruction whose error names what is there: that it has a position of its own tells it from what the compiler adds.
    pub fn at_name(&mut self, pos: u32) {
        self.at(pos);
        self.latent_is_own = true;
    }

    pub fn at_statement(&mut self, pos: u32, step: bool) {
        if step {
            self.latent_statement = Some(pos);
        }
        self.latent = Some(pos);
        self.latent_is_statement = true;
    }

    pub fn open_local(&mut self, name: &str, r: Reg) {
        let start = self.pc();
        self.variables.push(LocalVariable { name: name.into(), register: i32::from(r.0), start, end: u32::MAX });
    }

    pub fn close_locals(&mut self, from: usize) {
        let end = self.pc();
        if let Some(open) = self.variables.get_mut(from..) {
            open.iter_mut().filter(|l| l.end == u32::MAX).for_each(|l| l.end = end);
        }
    }

    pub fn locals_len(&self) -> usize {
        self.variables.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use j8bytecode::Asm;

    fn text(code: &Code) -> alloc::string::String {
        Asm::print(&code.insns).unwrap()
    }

    #[test]
    fn forward_and_backward_branches() {
        let mut e = Emitter::new(1, 1, false);
        let i = Reg::param(1); // the one local, after the one parameter
        e.wide(Op::LoadInt, i, 0);
        let head = e.loop_header();
        let mut out = Label::default();
        e.branch(Op::JumpIfGeImm, i.0, 10, &mut out);
        e.op(Op::AddImm, i, i, 1);
        e.branch_back(Op::JumpLoop, 0, 0, head);
        e.bind(&mut out);
        e.op(Op::Return, Reg(0), i, 0);
        let code = e.finish().unwrap();
        assert_eq!(text(&code), "  li         r3, 0\nL1:\n  jge.ri     r3, 10, L4\n  addi       r3, r3, 1\n  jloop      L1\nL4:\n  ret        r3\n");
        assert_eq!(code.registers, 4);
    }

    #[test]
    fn long_mode_reaches_through_jl() {
        let mut e = Emitter::new(0, 0, true);
        let mut out = Label::default();
        e.branch(Op::JumpIfTrue, 2, 0, &mut out);
        e.bind(&mut out);
        e.op(Op::Return, Reg(0), Reg(2), 0);
        let code = e.finish().unwrap();
        assert_eq!(text(&code), "  jt         r2, L2\n  j          L3\nL2:\n  jl         L3\nL3:\n  ret        r2\n");
    }

    #[test]
    fn overflowing_branch_asks_for_long_mode() {
        let mut e = Emitter::new(0, 0, false);
        let mut out = Label::default();
        e.jump(&mut out);
        e.bind(&mut out);
        for _ in 0..40_000 {
            e.op(Op::Mov, Reg(2), Reg(2), 0);
        }
        let mut far = Label::default();
        e.jump(&mut far);
        for _ in 0..40_000 {
            e.dead = false;
            e.op(Op::Mov, Reg(2), Reg(2), 0);
        }
        e.bind(&mut far);
        assert_eq!(e.finish().err(), Some(Overflow::Branches));
    }

    #[test]
    fn temporaries_and_pool() {
        let mut e = Emitter::new(2, 1, false);
        let m = e.mark();
        assert_eq!(e.temps(3), Reg(5));
        e.release_to(m);
        assert_eq!(e.temp(), Reg(5));
        assert_eq!(e.name("x"), 0);
        assert_eq!(e.name("y"), 1);
        assert_eq!(e.name("x"), 0);
    }

    #[test]
    fn more_constants_than_16_bits_can_name() {
        let mut e = Emitter::new(0, 0, false);
        let places: Vec<u32> = (0..100_000).map(|i| e.constant(Constant::Number(f64::from(i) + 0.5))).collect();
        assert!(places[99_999] > 0xffff);
        // Found again, and brought near for an instruction that needs that.
        assert_eq!(e.constant(Constant::Number(99_999.5)), places[99_999]);
        let near = e.near(Constant::Number(99_999.5));
        assert_eq!(e.near(Constant::Number(99_999.5)), near);
        assert_eq!(e.constant(Constant::Number(99_999.5)), u32::from(near));
        let code = e.finish().expect("it fits");
        for (i, &k) in (0..).zip(&places) {
            assert_eq!(code.constants[k as usize], Constant::Number(f64::from(i) + 0.5));
        }
        assert_eq!(code.constants[usize::from(near)], Constant::Number(99_999.5));
    }
}
