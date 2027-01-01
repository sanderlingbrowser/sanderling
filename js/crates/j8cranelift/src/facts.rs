//! What is true of a function's registers wherever control is, by its bytecode alone.
//!
//! It holds whether the interpreter or machine code ran what came before, so also where one takes over from the other.

use std::collections::BTreeSet;

// Sanderling: use FxHash collections for O(1) lookup tables while keeping the worklist sorted in `BTreeSet`.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use j8bytecode::{Constant, Insn, Op};
use j8executor::Source;

/// Of a register's value. From [`Fact::Number`] on, each implies those before it down to that.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Fact {
    Nothing,
    /// The variables of a scope. No instruction for values is ever given one.
    Context,
    Object,
    /// `true` or `false`.
    Bool,
    /// What an [`Op::IteratorNext`] says: `true`, `false` or `undefined`.
    Done,
    /// Where an iterator over an array is: a number without a fraction that is not less than zero, or `undefined`.
    Index,
    Number,
    /// A number without a fraction, neither NaN nor infinite: what small ones added to each other come to.
    Whole,
    /// [`Fact::Whole`] and never -0, of at most [`COUNT_BITS`]: a small one that others of up to [`STEP`] were added to. More would take hours of nothing
    /// but that. A script that does it gets other sums than those it should then, but no more: what is found by such a number is asked for as by any other.
    Count,
    /// [`Fact::Count`] and no farther from zero than 2^32.
    Small,
}

/// How many bits a [`Fact::Count`] has at most, without its sign: 2^47 steps, one in each cycle of a processor with 4 GHz, take nine hours.
pub const COUNT_BITS: u32 = 49;
/// The largest step of one.
const STEP: i16 = 4;

/// What is true of each register at one place.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Facts(Vec<Fact>);

/// The registers an instruction may write to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Writes {
    None,
    One(usize),
    /// Those that an [`Op::IteratorNext`] does: the value, whether the iterator is done, and the index. Or an [`Op::IteratorStart`]: the iterator and the index.
    Step(usize, usize, usize),
    /// This one, and those from the other on: a callee has its registers there.
    Call(usize, usize),
    Any,
}

impl Writes {
    pub fn of(op: Op, w: Insn) -> Self {
        let (d, y) = (usize::from(w.d()), usize::from(w.b()));
        match op {
            Op::Call => Self::Call(d, y),
            // The last two are given the values, and only what they return is written.
            Op::CallNamed | Op::CallGlobal | Op::CallRuntime | Op::CallIntrinsic => Self::Call(y, y),
            Op::IteratorNext => Self::Step(d, y, usize::from(w.a()) + 3),
            Op::IteratorStart => Self::Step(d, d + 3, d + 3),
            Op::LoopInc => Self::One(usize::from(w.a())),
            Op::Mov | Op::LoadInt | Op::LoadConst | Op::LoadUndefined | Op::LoadNull | Op::LoadTrue | Op::LoadFalse | Op::LoadHole | Op::LoadNewTarget => Self::One(d),
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Exp | Op::AddImm | Op::Neg | Op::ToNumber | Op::ToNumeric | Op::ToString => Self::One(d),
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar | Op::Shr | Op::Not => Self::One(d),
            Op::AndImm | Op::OrImm | Op::XorImm | Op::ShlImm | Op::SarImm | Op::ShrImm => Self::One(d),
            Op::Slt | Op::Sle | Op::Sgt | Op::Sge | Op::Seq | Op::Sne | Op::LooseEq | Op::ToBoolean | Op::LogicalNot => Self::One(d),
            Op::TestNull | Op::TestUndefined | Op::TestUndetectable | Op::TestTypeOf | Op::TypeOf => Self::One(d),
            Op::GetNamed | Op::GetKeyed | Op::ArgumentsLength | Op::ArgumentsAt | Op::LoadGlobal | Op::LoadGlobalTypeof | Op::LoadModule | Op::LoadContext | Op::ContextUp | Op::ContextOf => Self::One(d),
            Op::NewFunctionContext | Op::NewBlockContext | Op::NewCatchContext | Op::NewWithContext => Self::One(d),
            Op::NewClosure | Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty => Self::One(d),
            Op::In | Op::InstanceOf | Op::ToName | Op::ToObject | Op::ForInEnumerate | Op::ForInNext | Op::DeleteStrict | Op::DeleteSloppy => Self::One(d),
            // The names, twice, and how many there are.
            Op::ForInPrepare => Self::Call(d, d + 1),
            Op::JumpIfForInDone => Self::None,
            Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::SetKeyed | Op::SetKeyedSloppy | Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral => Self::None,
            Op::StoreGlobal | Op::StoreGlobalSloppy | Op::StoreContext | Op::StoreModule | Op::CheckHole | Op::CheckSuperCalled => Self::None,
            Op::Jump | Op::JumpLong | Op::JumpLoop | Op::JumpTable | Op::JumpIfTrue | Op::JumpIfFalse | Op::JumpIfReceiver => Self::None,
            Op::JumpIfUndefined | Op::JumpIfNotUndefined | Op::JumpIfNull | Op::JumpIfNotNull | Op::JumpIfNullish | Op::JumpIfNotNullish => Self::None,
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfEqImm | Op::JumpIfNeImm => Self::None,
            Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe | Op::JumpIfNotLt | Op::JumpIfNotLe | Op::JumpIfNotGt | Op::JumpIfNotGe => Self::None,
            Op::JumpIfLtImm | Op::JumpIfLeImm | Op::JumpIfGtImm | Op::JumpIfGeImm => Self::None,
            Op::JumpIfNotLtImm | Op::JumpIfNotLeImm | Op::JumpIfNotGtImm | Op::JumpIfNotGeImm => Self::None,
            _ => Self::Any,
        }
    }

    /// Whether register `r` may be written to.
    pub fn to(self, r: usize) -> bool {
        match self {
            Self::None => false,
            Self::One(d) => d == r,
            Self::Step(d, done, index) => d == r || done == r || index == r,
            Self::Call(d, from) => d == r || r >= from,
            Self::Any => true,
        }
    }
}

impl Facts {
    pub fn of_none() -> Self {
        Self(Vec::new())
    }

    fn new(registers: usize) -> Self {
        Self(vec![Fact::Nothing; registers])
    }

    pub fn of(&self, r: usize) -> Fact {
        self.0.get(r).copied().unwrap_or(Fact::Nothing)
    }

    /// The registers with a [`Fact::Count`].
    pub fn counts(&self) -> impl Iterator<Item = usize> {
        self.0.iter().enumerate().filter(|&(_, &fact)| fact >= Fact::Count).map(|(r, _)| r)
    }

    /// What is true of the value that `op` writes, if it writes one.
    pub fn made(&self, source: &Source, op: Op, w: Insn) -> Fact {
        use Fact::{Bool, Context, Count, Nothing, Number, Object, Small, Whole};
        let number = |r: u16| Some(self.of(usize::from(r))).filter(|&fact| fact >= Number).unwrap_or(Nothing);
        let (x, y) = (number(w.a()), number(w.b()));
        // A BigInt and a number throw together, so that one number makes a number.
        let either = x.max(y).min(Number);
        match op {
            Op::Mov => self.of(usize::from(w.a())),
            Op::ToNumeric | Op::ToString => x,
            Op::ToName if w.b() != 0 => x,
            Op::LoadTrue | Op::LoadFalse => Bool,
            Op::Slt | Op::Sle | Op::Sgt | Op::Sge | Op::Seq | Op::Sne | Op::LooseEq | Op::ToBoolean | Op::LogicalNot => Bool,
            Op::TestNull | Op::TestUndefined | Op::TestUndetectable | Op::TestTypeOf => Bool,
            Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty | Op::NewClosure => Object,
            // This one throws for a BigInt.
            Op::ToNumber => x.max(Number),
            Op::ContextUp | Op::NewFunctionContext | Op::NewBlockContext | Op::NewCatchContext | Op::NewWithContext => Context,
            Op::LoadInt | Op::ArgumentsLength => Small,
            Op::LoadConst => match source.code.constants.get(w.imm32() as usize) {
                Some(Constant::Number(n)) if n.fract() == 0.0 && n.abs() <= f64::from(u32::MAX) && (*n != 0.0 || n.is_sign_positive()) => Small,
                Some(Constant::Number(_)) => Number,
                _ => Nothing,
            },
            // The sums stop growing where the numbers are too far from each other for the small one to count, long before infinity.
            Op::Add | Op::Sub if x.min(y) == Small => Count,
            Op::Add | Op::Sub if x.min(y) >= Whole && x.max(y) == Small => Whole,
            Op::Mul if x.min(y) == Small => Whole,
            // Anything but a number may be a string.
            Op::Add => x.min(y).min(Number),
            Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Exp => either,
            Op::LoopInc => x.min(Count),
            Op::AddImm if x == Small || x == Count && w.imm16().unsigned_abs() <= STEP.unsigned_abs() => Count,
            Op::AddImm => x.min(Whole),
            // It makes -0.
            Op::Neg => x.min(Whole),
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar if either == Nothing => Nothing,
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar | Op::Shr => Small,
            Op::Not if x == Nothing => Nothing,
            Op::Not | Op::AndImm | Op::OrImm | Op::XorImm | Op::ShlImm | Op::SarImm | Op::ShrImm => Small,
            _ => Nothing,
        }
    }

    /// Goes past the instruction `w`.
    pub fn pass(&mut self, source: &Source, w: Insn) {
        let Some(op) = w.op() else { return self.0.fill(Fact::Nothing) };
        // They throw for anything else.
        if matches!(op, Op::LoadContext | Op::StoreContext | Op::ContextUp)
            && let Some(fact) = self.0.get_mut(usize::from(w.a()))
        {
            *fact = Fact::Context;
        }
        match Writes::of(op, w) {
            Writes::None => {}
            Writes::One(d) => {
                let made = self.made(source, op, w);
                if let Some(fact) = self.0.get_mut(d) {
                    *fact = made;
                }
            }
            Writes::Step(d, done, index) => {
                for r in [d, done, index] {
                    if let Some(fact) = self.0.get_mut(r) {
                        *fact = match () {
                            () if r == index => Fact::Index,
                            () if r == done => Fact::Done,
                            () => Fact::Nothing,
                        };
                    }
                }
            }
            Writes::Call(d, from) => {
                for r in core::iter::once(d).chain(from..self.0.len()) {
                    if let Some(fact) = self.0.get_mut(r) {
                        *fact = Fact::Nothing;
                    }
                }
            }
            Writes::Any => self.0.fill(Fact::Nothing),
        }
    }

    /// What is true where the branch `w` goes, given what is before it.
    fn branch(&self, w: Insn) -> Self {
        let mut facts = self.clone();
        if w.op() == Some(Op::JumpIfNotUndefined)
            && let Some(fact) = facts.0.get_mut(usize::from(w.a())).filter(|fact| **fact == Fact::Done)
        {
            *fact = Fact::Bool;
        }
        facts
    }

    /// Keeps what is also true in `other`; whether that was less.
    fn meet(&mut self, other: &Self) -> bool {
        let mut less = false;
        for (fact, other) in self.0.iter_mut().zip(&other.0) {
            let both = if fact == other || (*fact).min(*other) >= Fact::Number { (*fact).min(*other) } else { Fact::Nothing };
            less |= both != *fact;
            *fact = both;
        }
        less
    }

    /// What is true at each of `starts`, where control goes from `jumps` (by instruction, those it may jump to), and by itself. At `roots` it also comes from elsewhere.
    pub fn at_starts(source: &Source, starts: &HashSet<usize>, jumps: &HashMap<usize, Vec<usize>>, roots: impl IntoIterator<Item = usize>) -> HashMap<usize, Self> {
        /// The most work to do for a function: registers times places.
        const MOST: usize = 1 << 20;
        let registers = usize::from(source.code.registers);
        let nothing = Self::new(registers);
        let mut found: HashMap<usize, Self> = roots.into_iter().map(|pc| (pc, nothing.clone())).collect();
        if registers * starts.len() > MOST {
            return HashMap::default();
        }
        let mut open: BTreeSet<usize> = found.keys().copied().collect();
        while let Some(start) = open.pop_first() {
            let mut facts = found[&start].clone();
            let reach = |to: usize, facts: &Self, found: &mut HashMap<usize, Self>, open: &mut BTreeSet<usize>| {
                let less = match found.get_mut(&to) {
                    Some(known) => known.meet(facts),
                    None => found.insert(to, facts.clone()).is_none(),
                };
                if less {
                    open.insert(to);
                }
            };
            for pc in start..source.code.insns.len() {
                if pc > start && starts.contains(&pc) {
                    reach(pc, &facts, &mut found, &mut open);
                    break;
                }
                let w = source.code.insns[pc];
                facts.pass(source, w);
                for &to in jumps.get(&pc).into_iter().flatten() {
                    reach(to, &facts.branch(w), &mut found, &mut open);
                }
                if matches!(w.op(), Some(Op::Jump | Op::JumpLong | Op::JumpLoop | Op::Return | Op::Throw | Op::ReThrow | Op::Unreachable | Op::Abort)) {
                    break;
                }
            }
        }
        found
    }
}

/// The registers of no use at each of `starts`: whatever comes next, each is written before anybody reads it. `jumps` is as in [`Facts::at_starts`]. Nothing is
/// known of a function that catches what is thrown, and of the first two registers, which have the function and `this`.
pub fn unused(source: &Source, starts: &HashSet<usize>, jumps: &HashMap<usize, Vec<usize>>) -> HashMap<usize, Vec<usize>> {
    /// The most work to do for a function: registers times instructions, and how often to go through it.
    const MOST: usize = 1 << 21;
    const ROUNDS: usize = 8;
    const OURS: usize = 2;
    let insns = &source.code.insns;
    let registers = usize::from(source.code.registers);
    if !source.code.handlers.is_empty() || registers * insns.len() > MOST {
        return HashMap::default();
    }
    // Whether each is of use, at first at none; there are more in each round.
    let mut used: HashMap<usize, Vec<bool>> = starts.iter().map(|&pc| (pc, vec![false; registers])).collect();
    for _ in 0..ROUNDS {
        let mut more = false;
        let mut now = vec![false; registers];
        for (pc, &w) in insns.iter().enumerate().rev() {
            let Some(op) = w.op() else { return HashMap::default() };
            if matches!(op, Op::Jump | Op::JumpLong | Op::JumpLoop | Op::Return) {
                now.fill(false);
            }
            for used in jumps.get(&pc).into_iter().flatten().filter_map(|to| used.get(to)) {
                now.iter_mut().zip(used).for_each(|(now, &used)| *now |= used);
            }
            let [d, x, y] = [w.d(), w.a(), w.b()].map(usize::from);
            let writes = Writes::of(op, w);
            // A register that is only written is none of those that are read.
            let named = |&r: &usize| u16::try_from(r).is_ok_and(|r| w.names(r));
            let mut reads: Vec<usize> = [x, y].into_iter().filter(named).collect();
            match writes {
                Writes::One(_) if op == Op::ForInNext => {
                    _ = now.get_mut(d).map(|now| *now = false);
                    reads = vec![x, y + 1, y + 3];
                }
                Writes::One(r) if r == d => _ = now.get_mut(d).map(|now| *now = false),
                Writes::Step(..) if op == Op::IteratorNext => {
                    [d, y].iter().for_each(|&r| _ = now.get_mut(r).map(|now| *now = false));
                    reads = (x..x + 4).collect();
                }
                Writes::Step(..) => reads.extend(d..d + 4),
                Writes::Call(r, from) => {
                    _ = now.get_mut(r).map(|now| *now = false);
                    now.iter_mut().skip(from).for_each(|now| *now = true);
                }
                Writes::Any if op != Op::Return => now.fill(true),
                Writes::None | Writes::One(_) | Writes::Any => reads.extend(Some(d).filter(named)),
            }
            reads.iter().for_each(|&r| _ = now.get_mut(r).map(|now| *now = true));
            if let Some(used) = used.get_mut(&pc)
                && *used != now
            {
                used.copy_from_slice(&now);
                more = true;
            }
        }
        if !more {
            return used.into_iter().map(|(pc, used)| (pc, used.iter().enumerate().skip(OURS).filter(|(_, used)| !**used).map(|(r, _)| r).collect())).collect();
        }
    }
    HashMap::default()
}
