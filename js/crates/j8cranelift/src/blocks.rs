//! Where the blocks and loops of a function are.

// Sanderling: use FxHash collections for O(1) block/loop lookups instead of BTreeMap/BTreeSet.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use j8bytecode::{Arg, Constant, Fmt, Op};
use j8executor::WasmJitFunction;

pub struct Blocks {
    /// The first instructions of the blocks.
    pub starts: HashSet<usize>,
    /// The instructions from the header of each loop, by which it is known, to its last back edge.
    pub loops: HashMap<usize, usize>,
}

impl Blocks {
    /// None when the code goes where there is none.
    pub fn new(f: &WasmJitFunction<'_>) -> Option<Self> {
        let n = f.code.insns.len();
        let (mut starts, mut loops) = (HashSet::default(), HashMap::default());
        starts.insert(0);
        for pc in 0..n {
            let targets = Self::targets(f, pc)?;
            let op = f.code.insns[pc].op()?;
            if !targets.is_empty() || !Self::falls(op) || op == Op::JumpTable32 {
                starts.insert(pc + 1);
            }
            for t in targets {
                if t >= n {
                    return None;
                }
                starts.insert(t);
                if t <= pc {
                    loops.insert(t, pc + 1 - t);
                }
            }
        }
        starts.remove(&n);
        Some(Self { starts, loops })
    }

    /// The instruction `off` instructions from `pc`.
    pub fn at(pc: usize, off: i64) -> Option<usize> {
        usize::try_from(i64::try_from(pc).ok()?.checked_add(off)?).ok()
    }

    /// Where the instruction at `pc` may jump to.
    pub fn targets(f: &WasmJitFunction<'_>, pc: usize) -> Option<Vec<usize>> {
        let w = f.code.insns[pc];
        let op = w.op()?;
        match op {
            Op::JumpLong => Some(vec![Self::at(pc, i64::from(w.imm32().cast_signed()))?]),
            Op::JumpTable32 => match f.code.constants.get(usize::from(w.b())) {
                Some(Constant::JumpTable(t)) => t.iter().filter(|&&o| o != u32::MAX).map(|&o| Self::at(pc, i64::from(o))).collect(),
                _ => None,
            },
            _ if op.spec().fmt() == Fmt::B && op.spec().args()[2] == Arg::Off => Some(vec![Self::at(pc, i64::from(w.off()))?]),
            _ => Some(Vec::new()),
        }
    }

    /// Whether control can go on to the next instruction.
    pub fn falls(op: Op) -> bool {
        !matches!(
            op,
            Op::Jump | Op::JumpLong | Op::ReturnN | Op::Unreachable | Op::ReturnCall | Op::ReturnCallIndirect | Op::ReturnCallRef | Op::ThrowTag | Op::ThrowRef
        )
    }
}
