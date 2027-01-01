//! The 64-bit instruction word and the properties every opcode declares.
//!
//! ```text
//! 63          48 47          32 31          16 15    4 3   2 1    0
//! [     b:16    ][     a:16    ][     d:16    ][op:12 ][fmt ][  0  ]
//! ```
//!
//! The fields never move; the format only says whether a field is a register or part of an immediate:
//!
//! | format | text operands | fields |
//! |---|---|---|
//! | `R` | `d, a, b` | three 16-bit fields |
//! | `I` | `d, a, imm16` | `b` is a signed immediate |
//! | `B` | `a, b, off16` | `d` is a signed branch offset, in instructions, from the branch itself |
//! | `U` | `d, imm32` | `a` (low half) and `b` (high half) form a 32-bit immediate |

use crate::Op;

/// How an instruction's fields are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Fmt {
    R = 0,
    I = 1,
    B = 2,
    U = 3,
}

impl Fmt {
    const fn from_bits(bits: u64) -> Self {
        match bits & 3 {
            0 => Self::R,
            1 => Self::I,
            2 => Self::B,
            _ => Self::U,
        }
    }
}

/// An extension and the block of opcodes it owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ext {
    /// Control flow, moves, integer arithmetic, compare-and-branch: shared by JS and WebAssembly.
    Base,
    /// JS semantics: property access, generic operations, closures, iterators.
    J,
    /// Floating point.
    F,
    /// Linear memory and tables.
    M,
    /// WebAssembly GC.
    G,
    /// SIMD.
    V,
    /// Exceptions.
    E,
}

impl Ext {
    /// The opcodes `[start, end)` the extension owns.
    pub const fn block(self) -> (u16, u16) {
        match self {
            Self::Base => (0x000, 0x200),
            Self::J => (0x200, 0x600),
            Self::F => (0x600, 0x800),
            Self::M => (0x800, 0xA00),
            Self::G => (0xA00, 0xC00),
            Self::V => (0xC00, 0xF00),
            Self::E => (0xF00, 0x1000),
        }
    }

    pub const fn holds(self, code: u16) -> bool {
        let (start, end) = self.block();
        start <= code && code < end
    }
}

/// What an instruction records in its function's feedback table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeedbackKind {
    None,
    /// Shape, slot / holder, transition.
    Property,
    /// Cell and writability.
    Global,
    /// Target and its kind.
    Call,
    /// The operand and result types seen, and overflow.
    TypeHistory,
    /// Back-edge counter for tier-up.
    LoopCounter,
    /// Initial shape and elements kind of a literal.
    Allocation,
}

/// How one text operand is written and which bits it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arg {
    /// The field is unused and not written.
    None,
    /// `r12`
    Reg,
    /// `-5`: signed, 16 bits (32 in `U`).
    Imm,
    /// A label or `.+3` / `.-2`: a signed offset in instructions from the branch.
    Off,
    /// `#12`: a constant pool index.
    Pool,
    /// `2`: an unsigned count.
    Count,
}

/// Everything an opcode declares in its `#[op(...)]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpSpec {
    fmt: Fmt,
    ext: Ext,
    feedback: FeedbackKind,
    safepoint: bool,
    asm: &'static str,
    args: [Arg; 3],
}

impl OpSpec {
    #[doc(hidden)]
    pub const fn new(fmt: Fmt, ext: Ext, feedback: FeedbackKind, safepoint: bool, asm: &'static str, args: [Arg; 3]) -> Self {
        Self { fmt, ext, feedback, safepoint, asm, args }
    }

    pub const fn fmt(&self) -> Fmt {
        self.fmt
    }

    pub const fn ext(&self) -> Ext {
        self.ext
    }

    pub const fn feedback(&self) -> FeedbackKind {
        self.feedback
    }

    /// Whether it can allocate, call or throw.
    pub const fn safepoint(&self) -> bool {
        self.safepoint
    }

    /// The mnemonic.
    pub const fn mnemonic(&self) -> &'static str {
        self.asm
    }

    /// The text operands in print order; `U` has two, the third is `Arg::None`.
    pub const fn args(&self) -> [Arg; 3] {
        self.args
    }
}

/// Why a word is not an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsnError {
    UnknownOpcode(u16),
    /// The two lowest bits are always zero.
    ReservedBits(Op),
    BadFormat {
        op: Op,
        found: Fmt,
    },
}

impl core::error::Error for InsnError {}

impl core::fmt::Display for InsnError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownOpcode(c) => write!(f, "unknown opcode {c:#05x}"),
            Self::ReservedBits(op) => write!(f, "{op:?} with reserved bits set"),
            Self::BadFormat { op, found } => write!(f, "{op:?} is format {:?}, the word says {found:?}", op.spec().fmt()),
        }
    }
}

/// One instruction: a 64-bit word.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Insn(u64);

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap, reason = "bit-field packing: every field is extracted and stored at its own width")]
impl Insn {
    const fn pack(op: Op, d: u16, a: u16, b: u16) -> Self {
        let head = (op.code() as u64) << 4 | (op.spec().fmt() as u64) << 2;
        Self(head | (d as u64) << 16 | (a as u64) << 32 | (b as u64) << 48)
    }

    /// `R` and `I` (with `b` as the bits of the immediate).
    pub const fn dab(op: Op, d: u16, a: u16, b: u16) -> Self {
        Self::pack(op, d, a, b)
    }

    /// `B`: compare `a` with `b`, branch by `off` instructions.
    pub const fn branch(op: Op, a: u16, b: u16, off: i16) -> Self {
        Self::pack(op, off as u16, a, b)
    }

    /// `U`: `d` and a 32-bit immediate.
    pub const fn wide(op: Op, d: u16, imm: u32) -> Self {
        Self::pack(op, d, imm as u16, (imm >> 16) as u16)
    }

    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Sanderling: raw 12-bit opcode field without enum decoding, for hot comparisons.
    #[expect(clippy::inline_always, reason = "single shift-and-mask bitfield extraction")]
    #[inline(always)]
    pub const fn raw_op(self) -> u16 {
        ((self.0 >> 4) & 0xFFF) as u16
    }

    /// The opcode, unchecked: `None` when the field names no instruction.
    // Sanderling: force-inline `Insn::op` so hot decode loops fold `raw_op` + `Op::from_code`.
    #[expect(clippy::inline_always, reason = "hot instruction opcode decode")]
    #[inline(always)]
    pub const fn op(self) -> Option<Op> {
        Op::from_code(self.raw_op())
    }

    /// Checks the opcode, the format bits and the reserved bits against the opcode's declaration.
    pub fn check(self) -> Result<Op, InsnError> {
        let code = ((self.0 >> 4) & 0xFFF) as u16;
        let op = Op::from_code(code).ok_or(InsnError::UnknownOpcode(code))?;
        let found = Fmt::from_bits(self.0 >> 2);
        if found != op.spec().fmt() {
            return Err(InsnError::BadFormat { op, found });
        }
        let reserved = if matches!(op, Op::GetKeyed | Op::SetKeyed | Op::DefineKeyed | Op::In) { 0b11 & !Self::PRIVATE } else { 0b11 };
        if self.0 & reserved == 0 { Ok(op) } else { Err(InsnError::ReservedBits(op)) }
    }

    /// Set if the key of an [`Op::GetKeyed`], [`Op::SetKeyed`], [`Op::DefineKeyed`] or [`Op::In`] is surely a private name. They do the same without it.
    const PRIVATE: u64 = 1;

    /// This, for a private name.
    #[must_use]
    pub const fn with_private(self) -> Self {
        Self(self.0 | Self::PRIVATE)
    }

    /// Whether it is known to be for a private name.
    pub const fn is_private(self) -> bool {
        self.0 & Self::PRIVATE != 0
    }

    pub const fn d(self) -> u16 {
        (self.0 >> 16) as u16
    }

    pub const fn a(self) -> u16 {
        (self.0 >> 32) as u16
    }

    pub const fn b(self) -> u16 {
        (self.0 >> 48) as u16
    }

    /// `I`: the signed immediate in `b`.
    pub const fn imm16(self) -> i16 {
        self.b() as i16
    }

    /// `B`: the signed branch offset in `d`.
    pub const fn off(self) -> i16 {
        self.d() as i16
    }

    /// `U`: the 32-bit immediate in `a` and `b`.
    pub const fn imm32(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

impl core::fmt::Debug for Insn {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Insn({:#018x}", self.0)?;
        if let Some(op) = self.op() {
            write!(f, " {op:?}")?;
        }
        f.write_str(")")
    }
}
