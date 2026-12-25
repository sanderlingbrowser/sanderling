//! The instruction set: one hand-written variant per operation (Discussion #153, topics 3–8).
//!
//! Each `#[op(...)]` gives the opcode (`code`: stable across versions, inside its extension's block), the format,
//! the extension, the feedback entry kind, whether it is a safepoint, the mnemonic and, when they differ from the format's default, the kinds of the text operands (`args`, see `Arg`).
//!
//! Conventions:
//! - Calls and other instructions with more inputs than fields take a register range from `base`; calls write their
//!   results back into `base…` unless they name a destination.
//! - Where an operation needs one more input than its format has fields, `d` is that input as well as the result.
//! - An instruction means one thing. `Add` adds JS values, `Add32` i32s, `Add64` i64s and `FAdd` f64s, whichever language the code comes from.

/// One operation of the instruction set.
#[j8macros::isa]
pub enum Op {
    // ---- Base: moves and constants ----
    /// `d = a`.
    #[op(code = 0x000, fmt = R, ext = Base, asm = "mov", args = [reg, reg, none])]
    Mov,
    /// `d = imm32`, a number.
    #[op(code = 0x001, fmt = U, ext = Base, asm = "li")]
    LoadInt,
    /// `d = imm32` sign-extended to i64.
    #[op(code = 0x002, fmt = U, ext = Base, asm = "li64")]
    LoadInt64,
    /// `d = #k`: a pool constant.
    #[op(code = 0x003, fmt = U, ext = Base, asm = "lk", args = [reg, pool])]
    LoadConst,
    /// `d = undefined`.
    #[op(code = 0x004, fmt = U, ext = Base, asm = "undef", args = [reg, none])]
    LoadUndefined,
    /// `d = null`.
    #[op(code = 0x005, fmt = U, ext = Base, asm = "null", args = [reg, none])]
    LoadNull,
    /// `d = true`.
    #[op(code = 0x006, fmt = U, ext = Base, asm = "true", args = [reg, none])]
    LoadTrue,
    /// `d = false`.
    #[op(code = 0x007, fmt = U, ext = Base, asm = "false", args = [reg, none])]
    LoadFalse,
    /// `d = the hole` (uninitialized binding).
    #[op(code = 0x008, fmt = U, ext = Base, asm = "hole", args = [reg, none])]
    LoadHole,
    // ---- Base: arithmetic of JS values ----
    /// `d = a + b`.
    #[op(code = 0x009, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "add")]
    Add,
    /// `d = a - b`.
    #[op(code = 0x00a, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sub")]
    Sub,
    /// `d = a * b`.
    #[op(code = 0x00b, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "mul")]
    Mul,
    /// `d = a & b`.
    #[op(code = 0x00c, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "and")]
    And,
    /// `d = a | b`.
    #[op(code = 0x00d, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "or")]
    Or,
    /// `d = a ^ b`.
    #[op(code = 0x00e, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "xor")]
    Xor,
    /// `d = a << b`.
    #[op(code = 0x00f, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "shl")]
    Shl,
    /// `d = a >> b` (arithmetic; wasm `shr_s`).
    #[op(code = 0x010, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sar")]
    Sar,
    /// `d = a >>> b` (logical; wasm `shr_u`).
    #[op(code = 0x011, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "shr")]
    Shr,
    /// `d = a + imm16`; generic: `ToNumeric(a) + imm16` in `a`'s numeric type (`++` / `--`, also for BigInt).
    #[op(code = 0x012, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "addi")]
    AddImm,
    /// `d = a & imm16`.
    #[op(code = 0x013, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "andi")]
    AndImm,
    /// `d = a | imm16`.
    #[op(code = 0x014, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "ori")]
    OrImm,
    /// `d = a ^ imm16`.
    #[op(code = 0x015, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "xori")]
    XorImm,
    /// `d = a << imm16`.
    #[op(code = 0x016, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "shli")]
    ShlImm,
    /// `d = a >> imm16`.
    #[op(code = 0x017, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "sari")]
    SarImm,
    /// `d = a >>> imm16`.
    #[op(code = 0x018, fmt = I, ext = Base, feedback = TypeHistory, safepoint, asm = "shri")]
    ShrImm,
    /// `d = -a`.
    #[op(code = 0x019, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "neg", args = [reg, reg, none])]
    Neg,
    /// `d = ~a`.
    #[op(code = 0x01a, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "not", args = [reg, reg, none])]
    Not,
    // ---- Base: i32 ----
    /// `d = a div b`: signed division, traps on zero and overflow.
    #[op(code = 0x01b, fmt = R, ext = Base, wasm = 0x6d, asm = "div")]
    DivS,
    /// `d = a divu b`: unsigned division.
    #[op(code = 0x01c, fmt = R, ext = Base, wasm = 0x6e, asm = "divu")]
    DivU,
    /// `d = a rem b`: signed remainder.
    #[op(code = 0x01d, fmt = R, ext = Base, wasm = 0x6f, asm = "rem")]
    RemS,
    /// `d = a remu b`: unsigned remainder.
    #[op(code = 0x01e, fmt = R, ext = Base, wasm = 0x70, asm = "remu")]
    RemU,
    /// `d = a rotl b`: rotate left.
    #[op(code = 0x01f, fmt = R, ext = Base, wasm = 0x77, asm = "rotl")]
    Rotl,
    /// `d = a rotr b`: rotate right.
    #[op(code = 0x020, fmt = R, ext = Base, wasm = 0x78, asm = "rotr")]
    Rotr,
    /// `d = clz a`: count leading zeros.
    #[op(code = 0x021, fmt = R, ext = Base, wasm = 0x67, asm = "clz", args = [reg, reg, none])]
    Clz,
    /// `d = ctz a`: count trailing zeros.
    #[op(code = 0x022, fmt = R, ext = Base, wasm = 0x68, asm = "ctz", args = [reg, reg, none])]
    Ctz,
    /// `d = popcnt a`: population count.
    #[op(code = 0x023, fmt = R, ext = Base, wasm = 0x69, asm = "popcnt", args = [reg, reg, none])]
    Popcnt,
    /// `d = sext8 a`: sign-extend the low 8 bits.
    #[op(code = 0x024, fmt = R, ext = Base, wasm = 0xc0, asm = "sext8", args = [reg, reg, none])]
    Sext8,
    /// `d = sext16 a`: sign-extend the low 16 bits.
    #[op(code = 0x025, fmt = R, ext = Base, wasm = 0xc1, asm = "sext16", args = [reg, reg, none])]
    Sext16,
    /// `d = seqz a`: `a == 0`.
    #[op(code = 0x026, fmt = R, ext = Base, wasm = 0x45, asm = "seqz", args = [reg, reg, none])]
    Eqz,
    // ---- Base: i64, raw only (WebAssembly) ----
    /// `d = a add64 b` on i64.
    #[op(code = 0x027, fmt = R, ext = Base, wasm = 0x7c, asm = "add64")]
    Add64,
    /// `d = a sub64 b` on i64.
    #[op(code = 0x028, fmt = R, ext = Base, wasm = 0x7d, asm = "sub64")]
    Sub64,
    /// `d = a mul64 b` on i64.
    #[op(code = 0x029, fmt = R, ext = Base, wasm = 0x7e, asm = "mul64")]
    Mul64,
    /// `d = a div64 b` on i64.
    #[op(code = 0x02a, fmt = R, ext = Base, wasm = 0x7f, asm = "div64")]
    DivS64,
    /// `d = a divu64 b` on i64.
    #[op(code = 0x02b, fmt = R, ext = Base, wasm = 0x80, asm = "divu64")]
    DivU64,
    /// `d = a rem64 b` on i64.
    #[op(code = 0x02c, fmt = R, ext = Base, wasm = 0x81, asm = "rem64")]
    RemS64,
    /// `d = a remu64 b` on i64.
    #[op(code = 0x02d, fmt = R, ext = Base, wasm = 0x82, asm = "remu64")]
    RemU64,
    /// `d = a and64 b` on i64.
    #[op(code = 0x02e, fmt = R, ext = Base, wasm = 0x83, asm = "and64")]
    And64,
    /// `d = a or64 b` on i64.
    #[op(code = 0x02f, fmt = R, ext = Base, wasm = 0x84, asm = "or64")]
    Or64,
    /// `d = a xor64 b` on i64.
    #[op(code = 0x030, fmt = R, ext = Base, wasm = 0x85, asm = "xor64")]
    Xor64,
    /// `d = a shl64 b` on i64.
    #[op(code = 0x031, fmt = R, ext = Base, wasm = 0x86, asm = "shl64")]
    Shl64,
    /// `d = a sar64 b` on i64.
    #[op(code = 0x032, fmt = R, ext = Base, wasm = 0x87, asm = "sar64")]
    Sar64,
    /// `d = a shr64 b` on i64.
    #[op(code = 0x033, fmt = R, ext = Base, wasm = 0x88, asm = "shr64")]
    Shr64,
    /// `d = a rotl64 b` on i64.
    #[op(code = 0x034, fmt = R, ext = Base, wasm = 0x89, asm = "rotl64")]
    Rotl64,
    /// `d = a rotr64 b` on i64.
    #[op(code = 0x035, fmt = R, ext = Base, wasm = 0x8a, asm = "rotr64")]
    Rotr64,
    /// `d = clz64 a` on i64.
    #[op(code = 0x036, fmt = R, ext = Base, wasm = 0x79, asm = "clz64", args = [reg, reg, none])]
    Clz64,
    /// `d = ctz64 a` on i64.
    #[op(code = 0x037, fmt = R, ext = Base, wasm = 0x7a, asm = "ctz64", args = [reg, reg, none])]
    Ctz64,
    /// `d = popcnt64 a` on i64.
    #[op(code = 0x038, fmt = R, ext = Base, wasm = 0x7b, asm = "popcnt64", args = [reg, reg, none])]
    Popcnt64,
    /// `d = sext8.64 a` on i64.
    #[op(code = 0x039, fmt = R, ext = Base, wasm = 0xc2, asm = "sext8.64", args = [reg, reg, none])]
    Sext8To64,
    /// `d = sext16.64 a` on i64.
    #[op(code = 0x03a, fmt = R, ext = Base, wasm = 0xc3, asm = "sext16.64", args = [reg, reg, none])]
    Sext16To64,
    /// `d = sext32.64 a` on i64.
    #[op(code = 0x03b, fmt = R, ext = Base, wasm = 0xc4, asm = "sext32.64", args = [reg, reg, none])]
    Sext32To64,
    /// `d = seqz64 a` on i64.
    #[op(code = 0x03c, fmt = R, ext = Base, wasm = 0x50, asm = "seqz64", args = [reg, reg, none])]
    Eqz64,
    /// `d = a` wrapped to i32.
    #[op(code = 0x03d, fmt = R, ext = Base, wasm = 0xa7, asm = "cvt.i32.i64", args = [reg, reg, none])]
    WrapI64,
    /// `d = a` sign-extended to i64.
    #[op(code = 0x03e, fmt = R, ext = Base, wasm = 0xac, asm = "cvt.i64.i32.s", args = [reg, reg, none])]
    ExtendI32S,
    /// `d = a` zero-extended to i64.
    #[op(code = 0x03f, fmt = R, ext = Base, wasm = 0xad, asm = "cvt.i64.i32.u", args = [reg, reg, none])]
    ExtendI32U,
    // ---- Base: comparisons producing a value: generic is JS (a boolean), raw is i32 (0 or 1) ----
    /// `d = `a === b``.
    #[op(code = 0x040, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "seq")]
    Seq,
    /// `d = `a !== b``.
    #[op(code = 0x041, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sne")]
    Sne,
    /// `d = `a < b``.
    #[op(code = 0x042, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "slt")]
    Slt,
    /// `d = `a <= b``.
    #[op(code = 0x043, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sle")]
    Sle,
    /// `d = `a > b``.
    #[op(code = 0x044, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sgt")]
    Sgt,
    /// `d = `a >= b``.
    #[op(code = 0x045, fmt = R, ext = Base, feedback = TypeHistory, safepoint, asm = "sge")]
    Sge,
    /// `d = a sltu b`, unsigned i32.
    #[op(code = 0x046, fmt = R, ext = Base, wasm = 0x49, asm = "sltu")]
    SltU,
    /// `d = a sleu b`, unsigned i32.
    #[op(code = 0x047, fmt = R, ext = Base, wasm = 0x4d, asm = "sleu")]
    SleU,
    /// `d = a sgtu b`, unsigned i32.
    #[op(code = 0x048, fmt = R, ext = Base, wasm = 0x4b, asm = "sgtu")]
    SgtU,
    /// `d = a sgeu b`, unsigned i32.
    #[op(code = 0x049, fmt = R, ext = Base, wasm = 0x4f, asm = "sgeu")]
    SgeU,
    /// `d = a seq64 b` on i64.
    #[op(code = 0x04a, fmt = R, ext = Base, wasm = 0x51, asm = "seq64")]
    Seq64,
    /// `d = a sne64 b` on i64.
    #[op(code = 0x04b, fmt = R, ext = Base, wasm = 0x52, asm = "sne64")]
    Sne64,
    /// `d = a slt64 b` on i64.
    #[op(code = 0x04c, fmt = R, ext = Base, wasm = 0x53, asm = "slt64")]
    Slt64,
    /// `d = a sltu64 b` on i64.
    #[op(code = 0x04d, fmt = R, ext = Base, wasm = 0x54, asm = "sltu64")]
    SltU64,
    /// `d = a sle64 b` on i64.
    #[op(code = 0x04e, fmt = R, ext = Base, wasm = 0x57, asm = "sle64")]
    Sle64,
    /// `d = a sleu64 b` on i64.
    #[op(code = 0x04f, fmt = R, ext = Base, wasm = 0x58, asm = "sleu64")]
    SleU64,
    /// `d = a sgt64 b` on i64.
    #[op(code = 0x050, fmt = R, ext = Base, wasm = 0x55, asm = "sgt64")]
    Sgt64,
    /// `d = a sgtu64 b` on i64.
    #[op(code = 0x051, fmt = R, ext = Base, wasm = 0x56, asm = "sgtu64")]
    SgtU64,
    /// `d = a sge64 b` on i64.
    #[op(code = 0x052, fmt = R, ext = Base, wasm = 0x59, asm = "sge64")]
    Sge64,
    /// `d = a sgeu64 b` on i64.
    #[op(code = 0x053, fmt = R, ext = Base, wasm = 0x5a, asm = "sgeu64")]
    SgeU64,
    // ---- Base: control flow ----
    /// Jump by `off`.
    #[op(code = 0x054, fmt = B, ext = Base, asm = "j", args = [none, none, off])]
    Jump,
    /// Jump back by `off`: a loop back-edge with an interrupt check.
    #[op(code = 0x055, fmt = B, ext = Base, feedback = LoopCounter, safepoint, asm = "jloop", args = [none, none, off])]
    JumpLoop,
    /// Jump by the 32-bit offset `imm`: for targets beyond the 16-bit offset of `B`.
    #[op(code = 0x077, fmt = U, ext = Base, asm = "jl", args = [none, off])]
    JumpLong,
    /// Branch when `a === b`.
    #[op(code = 0x056, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jeq")]
    JumpIfEq,
    /// Branch when `a !== b`.
    #[op(code = 0x057, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jne")]
    JumpIfNe,
    /// Branch when `a < b`.
    #[op(code = 0x058, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jlt")]
    JumpIfLt,
    /// Branch when `a <= b`.
    #[op(code = 0x059, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jle")]
    JumpIfLe,
    /// Branch when `a > b`.
    #[op(code = 0x05a, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jgt")]
    JumpIfGt,
    /// Branch when `a >= b`.
    #[op(code = 0x05b, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jge")]
    JumpIfGe,
    /// Branch when `a === imm16`.
    #[op(code = 0x05c, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jeq.ri", args = [reg, imm, off])]
    JumpIfEqImm,
    /// Branch when `a !== imm16`.
    #[op(code = 0x05d, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jne.ri", args = [reg, imm, off])]
    JumpIfNeImm,
    /// Branch when `a < imm16`.
    #[op(code = 0x05e, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jlt.ri", args = [reg, imm, off])]
    JumpIfLtImm,
    /// Branch when `a <= imm16`.
    #[op(code = 0x05f, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jle.ri", args = [reg, imm, off])]
    JumpIfLeImm,
    /// Branch when `a > imm16`.
    #[op(code = 0x060, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jgt.ri", args = [reg, imm, off])]
    JumpIfGtImm,
    /// Branch when `a >= imm16`.
    #[op(code = 0x061, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jge.ri", args = [reg, imm, off])]
    JumpIfGeImm,
    /// Branch unless `a < b`: also when either is NaN.
    #[op(code = 0x078, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnlt")]
    JumpIfNotLt,
    /// Branch unless `a <= b`: also when either is NaN.
    #[op(code = 0x079, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnle")]
    JumpIfNotLe,
    /// Branch unless `a > b`: also when either is NaN.
    #[op(code = 0x07a, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jngt")]
    JumpIfNotGt,
    /// Branch unless `a >= b`: also when either is NaN.
    #[op(code = 0x07b, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnge")]
    JumpIfNotGe,
    /// Branch unless `a < imm16`: also when `a` is NaN.
    #[op(code = 0x07c, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnlt.ri", args = [reg, imm, off])]
    JumpIfNotLtImm,
    /// Branch unless `a <= imm16`: also when `a` is NaN.
    #[op(code = 0x07d, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnle.ri", args = [reg, imm, off])]
    JumpIfNotLeImm,
    /// Branch unless `a > imm16`: also when `a` is NaN.
    #[op(code = 0x07e, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jngt.ri", args = [reg, imm, off])]
    JumpIfNotGtImm,
    /// Branch unless `a >= imm16`: also when `a` is NaN.
    #[op(code = 0x07f, fmt = B, ext = Base, feedback = TypeHistory, safepoint, asm = "jnge.ri", args = [reg, imm, off])]
    JumpIfNotGeImm,
    /// Branch on unsigned i32 `lt`.
    #[op(code = 0x062, fmt = B, ext = Base, asm = "jltu")]
    JumpIfLtU,
    /// Branch on unsigned i32 `le`.
    #[op(code = 0x063, fmt = B, ext = Base, asm = "jleu")]
    JumpIfLeU,
    /// Branch on unsigned i32 `gt`.
    #[op(code = 0x064, fmt = B, ext = Base, asm = "jgtu")]
    JumpIfGtU,
    /// Branch on unsigned i32 `ge`.
    #[op(code = 0x065, fmt = B, ext = Base, asm = "jgeu")]
    JumpIfGeU,
    /// Branch when the i32 `a` is 0.
    #[op(code = 0x066, fmt = B, ext = Base, asm = "jz", args = [reg, none, off])]
    JumpIfZero,
    /// Branch when the i32 `a` is not 0.
    #[op(code = 0x067, fmt = B, ext = Base, asm = "jnz", args = [reg, none, off])]
    JumpIfNonZero,
    /// `a += 1`; branch back by `off` when `a < b`; interrupt check.
    #[op(code = 0x068, fmt = B, ext = Base, feedback = LoopCounter, safepoint, asm = "loopinc")]
    LoopInc,
    /// Jump through table `#k` (offsets from this instruction) indexed by `a - d`, `d` the first case; out of range falls
    /// through (non-integers too).
    #[op(code = 0x069, fmt = I, ext = Base, asm = "jtab", args = [imm, reg, pool])]
    JumpTable,
    /// `d = d != 0 ? a : b` (the condition comes in `d`).
    #[op(code = 0x06a, fmt = R, ext = Base, wasm = 0x1b, asm = "select")]
    Select,
    // ---- Base: i32 (the unsigned and 64-bit operations are above) ----
    /// `d = imm32` as i32.
    #[op(code = 0x080, fmt = U, ext = Base, asm = "li32")]
    LoadInt32,
    /// `d = #k`: the i64 or f64 bits of a pool constant.
    #[op(code = 0x081, fmt = U, ext = Base, asm = "lbits", args = [reg, pool])]
    LoadBits,
    /// `d = a + b` on i32, wrapping.
    #[op(code = 0x082, fmt = R, ext = Base, wasm = 0x6a, asm = "add32")]
    Add32,
    /// `d = a - b` on i32, wrapping.
    #[op(code = 0x083, fmt = R, ext = Base, wasm = 0x6b, asm = "sub32")]
    Sub32,
    /// `d = a * b` on i32, wrapping.
    #[op(code = 0x084, fmt = R, ext = Base, wasm = 0x6c, asm = "mul32")]
    Mul32,
    /// `d = a & b` on i32.
    #[op(code = 0x085, fmt = R, ext = Base, wasm = 0x71, asm = "and32")]
    And32,
    /// `d = a | b` on i32.
    #[op(code = 0x086, fmt = R, ext = Base, wasm = 0x72, asm = "or32")]
    Or32,
    /// `d = a ^ b` on i32.
    #[op(code = 0x087, fmt = R, ext = Base, wasm = 0x73, asm = "xor32")]
    Xor32,
    /// `d = a << b` on i32.
    #[op(code = 0x088, fmt = R, ext = Base, wasm = 0x74, asm = "shl32")]
    Shl32,
    /// `d = a >> b` on i32, arithmetic.
    #[op(code = 0x089, fmt = R, ext = Base, wasm = 0x75, asm = "sar32")]
    Sar32,
    /// `d = a >>> b` on i32, logical.
    #[op(code = 0x08a, fmt = R, ext = Base, wasm = 0x76, asm = "shr32")]
    Shr32,
    /// `d = a == b` on i32.
    #[op(code = 0x08b, fmt = R, ext = Base, wasm = 0x46, asm = "seq32")]
    Seq32,
    /// `d = a != b` on i32.
    #[op(code = 0x08c, fmt = R, ext = Base, wasm = 0x47, asm = "sne32")]
    Sne32,
    /// `d = a < b` on i32, signed.
    #[op(code = 0x08d, fmt = R, ext = Base, wasm = 0x48, asm = "slt32")]
    Slt32,
    /// `d = a <= b` on i32, signed.
    #[op(code = 0x08e, fmt = R, ext = Base, wasm = 0x4c, asm = "sle32")]
    Sle32,
    /// `d = a > b` on i32, signed.
    #[op(code = 0x08f, fmt = R, ext = Base, wasm = 0x4a, asm = "sgt32")]
    Sgt32,
    /// `d = a >= b` on i32, signed.
    #[op(code = 0x090, fmt = R, ext = Base, wasm = 0x4e, asm = "sge32")]
    Sge32,
    /// Jump by entry `a - d` of the table `#b` on i32, or fall through when there is none.
    #[op(code = 0x091, fmt = I, ext = Base, asm = "jtab32", args = [imm, reg, pool])]
    JumpTable32,
    // ---- Base: calls: callee in `base`, receiver in `base + 1`, arguments after it ----
    /// `d = base(base + 1, args…)`, `argc` arguments.
    #[op(code = 0x06b, fmt = R, ext = Base, feedback = Call, safepoint, asm = "call", args = [reg, count, reg])]
    Call,
    /// Call WebAssembly function `f` with the `argc` argument words from `base` (a `v128` takes two); results into
    /// `base…`.
    #[op(code = 0x06c, fmt = R, ext = Base, safepoint, wasm = 0x10, asm = "call.fn", args = [count, count, reg])]
    CallFunction,
    /// Call through table and signature `#k`: the `argc` argument words from `base`, then the index at `base + argc`;
    /// results into `base…`.
    #[op(code = 0x06d, fmt = R, ext = Base, safepoint, wasm = 0x11, asm = "call.ind", args = [pool, count, reg])]
    CallIndirect,
    /// Call a function reference: the `argc` argument words from `base`, then the reference at `base + argc`; results
    /// into `base…`.
    #[op(code = 0x06e, fmt = R, ext = Base, safepoint, wasm = 0x14, asm = "call.ref", args = [none, count, reg])]
    CallRef,
    /// Tail-call WebAssembly function `f`, operands as `call.fn`.
    #[op(code = 0x06f, fmt = R, ext = Base, safepoint, wasm = 0x12, asm = "tcall.fn", args = [count, count, reg])]
    ReturnCall,
    /// Tail-call through table and signature `#k`, operands as `call.ind`.
    #[op(code = 0x070, fmt = R, ext = Base, safepoint, wasm = 0x13, asm = "tcall.ind", args = [pool, count, reg])]
    ReturnCallIndirect,
    /// Tail-call a function reference, operands as `call.ref`.
    #[op(code = 0x071, fmt = R, ext = Base, safepoint, wasm = 0x15, asm = "tcall.ref", args = [none, count, reg])]
    ReturnCallRef,
    /// Return `a`.
    #[op(code = 0x072, fmt = R, ext = Base, wasm = 0xf, asm = "ret", args = [none, reg, none])]
    Return,
    /// Return the `n` values `a…`.
    #[op(code = 0x073, fmt = R, ext = Base, asm = "retn", args = [none, reg, count])]
    ReturnN,
    /// Trap.
    #[op(code = 0x074, fmt = R, ext = Base, wasm = 0x0, asm = "unreachable", args = [none, none, none])]
    Unreachable,
    /// `debugger` statement.
    #[op(code = 0x075, fmt = R, ext = Base, safepoint, asm = "debugger", args = [none, none, none])]
    Debugger,
    /// Internal error `imm`.
    #[op(code = 0x076, fmt = U, ext = Base, asm = "abort", args = [none, imm])]
    Abort,
    // ---- J: literals and closures ----
    /// `d = ` a closure of function `#k` in context `a`.
    #[op(code = 0x200, fmt = I, ext = J, safepoint, asm = "new.closure", args = [reg, reg, pool])]
    NewClosure,
    /// `d = ` an object from boilerplate `#k`.
    #[op(code = 0x201, fmt = U, ext = J, feedback = Allocation, safepoint, asm = "new.obj", args = [reg, pool])]
    NewObject,
    /// `d = {}`.
    #[op(code = 0x202, fmt = U, ext = J, safepoint, asm = "new.obj0", args = [reg, none])]
    NewObjectEmpty,
    /// `d = ` an array from boilerplate `#k`.
    #[op(code = 0x203, fmt = U, ext = J, feedback = Allocation, safepoint, asm = "new.arr", args = [reg, pool])]
    NewArray,
    /// `d = []`.
    #[op(code = 0x204, fmt = U, ext = J, feedback = Allocation, safepoint, asm = "new.arr0", args = [reg, none])]
    NewArrayEmpty,
    /// `d = ` the regular expression literal with pattern `#k` and flags `n`.
    #[op(code = 0x205, fmt = I, ext = J, safepoint, asm = "new.regexp", args = [reg, count, pool])]
    NewRegExp,
    /// `d = ` the template object `#k`.
    #[op(code = 0x206, fmt = U, ext = J, safepoint, asm = "get.template", args = [reg, pool])]
    GetTemplateObject,
    /// `d = ` a sloppy `arguments` object whose elements alias the parameters held in context `a`.
    #[op(code = 0x207, fmt = R, ext = J, safepoint, asm = "args.mapped", args = [reg, reg, none])]
    NewMappedArguments,
    /// `d = ` a strict `arguments` object.
    #[op(code = 0x208, fmt = U, ext = J, safepoint, asm = "args.unmapped", args = [reg, none])]
    NewUnmappedArguments,
    /// `d = ` the rest parameter array.
    #[op(code = 0x209, fmt = U, ext = J, safepoint, asm = "args.rest", args = [reg, none])]
    NewRestParameter,
    // ---- J: properties ----
    /// `d = a.name`.
    #[op(code = 0x20a, fmt = I, ext = J, feedback = Property, safepoint, asm = "get.named", args = [reg, reg, pool])]
    GetNamed,
    /// `a.name = d` in strict code.
    #[op(code = 0x20b, fmt = I, ext = J, feedback = Property, safepoint, asm = "set.named", args = [reg, reg, pool])]
    SetNamed,
    /// Define own property `a.name = d`.
    #[op(code = 0x20c, fmt = I, ext = J, feedback = Property, safepoint, asm = "def.named", args = [reg, reg, pool])]
    DefineNamed,
    /// `d = super.name` with receiver `d` and home object `a`.
    #[op(code = 0x20d, fmt = I, ext = J, safepoint, asm = "get.super", args = [reg, reg, pool])]
    GetNamedSuper,
    /// `d = a[b]`.
    #[op(code = 0x20e, fmt = R, ext = J, feedback = Property, safepoint, asm = "get.keyed")]
    GetKeyed,
    /// `a[b] = d` in strict code.
    #[op(code = 0x20f, fmt = R, ext = J, feedback = Property, safepoint, asm = "set.keyed")]
    SetKeyed,
    /// Define own property `a[b] = d`.
    #[op(code = 0x210, fmt = R, ext = J, feedback = Property, safepoint, asm = "def.keyed")]
    DefineKeyed,
    /// Define `a[b] = d` in an object literal.
    #[op(code = 0x211, fmt = R, ext = J, feedback = Property, safepoint, asm = "def.lit")]
    DefineInLiteral,
    /// Define `a[b] = d` in an object literal and name the function `d` after `b`.
    #[op(code = 0x212, fmt = R, ext = J, feedback = Property, safepoint, asm = "def.lit.name")]
    DefineInLiteralNamed,
    /// `a[b] = d` in an array literal.
    #[op(code = 0x213, fmt = R, ext = J, feedback = Property, safepoint, asm = "set.inarray")]
    SetInArrayLiteral,
    /// `d = delete a[b]` (strict).
    #[op(code = 0x214, fmt = R, ext = J, safepoint, asm = "del")]
    DeleteStrict,
    /// `d = delete a[b]` (sloppy).
    #[op(code = 0x215, fmt = R, ext = J, safepoint, asm = "del.sloppy")]
    DeleteSloppy,
    /// `d = a in b`.
    #[op(code = 0x216, fmt = R, ext = J, feedback = Property, safepoint, asm = "in")]
    In,
    /// `d = a instanceof b`.
    #[op(code = 0x217, fmt = R, ext = J, feedback = Call, safepoint, asm = "instof")]
    InstanceOf,
    // ---- J: globals, lookup slots, modules ----
    /// `d = ` global `#name`.
    #[op(code = 0x218, fmt = U, ext = J, feedback = Global, safepoint, asm = "ld.global", args = [reg, pool])]
    LoadGlobal,
    /// `d = ` global `#name`, `undefined` when missing (inside `typeof`).
    #[op(code = 0x219, fmt = U, ext = J, feedback = Global, safepoint, asm = "ld.global.typeof", args = [reg, pool])]
    LoadGlobalTypeof,
    /// Global `#name = d` in strict code: an undeclared name throws.
    #[op(code = 0x21a, fmt = U, ext = J, feedback = Global, safepoint, asm = "st.global", args = [reg, pool])]
    StoreGlobal,
    /// `d = ` the dynamically scoped `#name`, looked up from context `a`.
    #[op(code = 0x21b, fmt = I, ext = J, safepoint, asm = "ld.lookup", args = [reg, reg, pool])]
    LoadLookup,
    /// `d = ` the dynamically scoped `#name` inside `typeof`, looked up from context `a`.
    #[op(code = 0x21c, fmt = I, ext = J, safepoint, asm = "ld.lookup.typeof", args = [reg, reg, pool])]
    LoadLookupTypeof,
    /// Dynamically scoped `#name = d` (strict), looked up from context `a`.
    #[op(code = 0x21d, fmt = I, ext = J, safepoint, asm = "st.lookup", args = [reg, reg, pool])]
    StoreLookupStrict,
    /// Dynamically scoped `#name = d` (sloppy), looked up from context `a`.
    #[op(code = 0x21e, fmt = I, ext = J, safepoint, asm = "st.lookup.sloppy", args = [reg, reg, pool])]
    StoreLookupSloppy,
    /// `d = delete #name`, looked up from context `a`.
    #[op(code = 0x21f, fmt = I, ext = J, safepoint, asm = "del.lookup", args = [reg, reg, pool])]
    DeleteLookup,
    /// `d = ` module variable `imm` (imports negative).
    #[op(code = 0x220, fmt = U, ext = J, safepoint, asm = "ld.module")]
    LoadModule,
    /// Module variable `imm = d`.
    #[op(code = 0x221, fmt = U, ext = J, asm = "st.module")]
    StoreModule,
    // ---- J: contexts: a context is an ordinary register (5c) ----
    /// `d = ` slot `n` of context `a`.
    #[op(code = 0x222, fmt = I, ext = J, asm = "ld.ctx", args = [reg, reg, count])]
    LoadContext,
    /// Slot `n` of context `a = d`.
    #[op(code = 0x223, fmt = I, ext = J, asm = "st.ctx", args = [reg, reg, count])]
    StoreContext,
    /// `d = ` the `n`-th parent of context `a`.
    #[op(code = 0x224, fmt = I, ext = J, asm = "ctx.up", args = [reg, reg, count])]
    ContextUp,
    /// `d = ` a function context for scope `#k` with parent `a`.
    #[op(code = 0x225, fmt = I, ext = J, safepoint, asm = "ctx.fn", args = [reg, reg, pool])]
    NewFunctionContext,
    /// `d = ` a block context for scope `#k` with parent `a`.
    #[op(code = 0x226, fmt = I, ext = J, safepoint, asm = "ctx.block", args = [reg, reg, pool])]
    NewBlockContext,
    /// `d = ` a catch context for scope `#k` binding `a`, parent `d`.
    #[op(code = 0x227, fmt = I, ext = J, safepoint, asm = "ctx.catch", args = [reg, reg, pool])]
    NewCatchContext,
    /// `d = ` a `with` context for scope `#k` over object `a`, parent `d`.
    #[op(code = 0x228, fmt = I, ext = J, safepoint, asm = "ctx.with", args = [reg, reg, pool])]
    NewWithContext,
    /// `d = new.target` (from the control stack, 5c).
    #[op(code = 0x229, fmt = U, ext = J, asm = "ld.newtarget", args = [reg, none])]
    LoadNewTarget,
    // ---- J: checks ----
    /// Throw a ReferenceError naming `#name` when `d` is the hole.
    #[op(code = 0x22a, fmt = U, ext = J, safepoint, asm = "chk.hole", args = [reg, pool])]
    CheckHole,
    /// Throw when `d` (this) is the hole: `super()` was not called.
    #[op(code = 0x22b, fmt = U, ext = J, safepoint, asm = "chk.super.called", args = [reg, none])]
    CheckSuperCalled,
    /// Throw when `d` (this) is not the hole: `super()` was called twice.
    #[op(code = 0x22c, fmt = U, ext = J, safepoint, asm = "chk.super.uncalled", args = [reg, none])]
    CheckSuperNotCalled,
    /// Throw when `d` is not a constructor.
    #[op(code = 0x22d, fmt = U, ext = J, safepoint, asm = "chk.superctor", args = [reg, none])]
    CheckSuperConstructor,
    // ---- J: operators with JS semantics only ----
    /// `d = a / b`; guarded speculates int32 with an exact int32 result.
    #[op(code = 0x22e, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "div.js")]
    Div,
    /// `d = a % b`; guarded speculates int32.
    #[op(code = 0x22f, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "mod")]
    Mod,
    /// `d = a ** b`.
    #[op(code = 0x230, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "pow")]
    Exp,
    /// `d = a == b`.
    #[op(code = 0x231, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "eq")]
    LooseEq,
    /// `d = typeof a`.
    #[op(code = 0x232, fmt = R, ext = J, asm = "typeof", args = [reg, reg, none])]
    TypeOf,
    /// `d = typeof a == ` kind `n` (number, string, symbol, boolean, bigint, undefined, function, object).
    #[op(code = 0x233, fmt = I, ext = J, asm = "istype", args = [reg, reg, count])]
    TestTypeOf,
    /// `d = a === null`.
    #[op(code = 0x234, fmt = R, ext = J, asm = "isnull", args = [reg, reg, none])]
    TestNull,
    /// `d = a === undefined`.
    #[op(code = 0x235, fmt = R, ext = J, asm = "isundef", args = [reg, reg, none])]
    TestUndefined,
    /// `d = a == null`.
    #[op(code = 0x236, fmt = R, ext = J, asm = "isundetectable", args = [reg, reg, none])]
    TestUndetectable,
    /// `d = ToBoolean(a)`.
    #[op(code = 0x237, fmt = R, ext = J, feedback = TypeHistory, asm = "tobool", args = [reg, reg, none])]
    ToBoolean,
    /// `d = !a`.
    #[op(code = 0x238, fmt = R, ext = J, feedback = TypeHistory, asm = "lnot", args = [reg, reg, none])]
    LogicalNot,
    /// `d = ToNumber(a)`.
    #[op(code = 0x239, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "tonum", args = [reg, reg, none])]
    ToNumber,
    /// `d = ToNumeric(a)`.
    #[op(code = 0x23a, fmt = R, ext = J, feedback = TypeHistory, safepoint, asm = "tonumeric", args = [reg, reg, none])]
    ToNumeric,
    /// `d = ToString(a)`.
    #[op(code = 0x23b, fmt = R, ext = J, safepoint, asm = "tostr", args = [reg, reg, none])]
    ToString,
    /// `d = ToPropertyKey(a)`.
    #[op(code = 0x23c, fmt = R, ext = J, safepoint, asm = "toname", args = [reg, reg, none])]
    ToName,
    /// `d = ToObject(a)`.
    #[op(code = 0x23d, fmt = R, ext = J, safepoint, asm = "toobj", args = [reg, reg, none])]
    ToObject,
    // ---- J: branches on JS values ----
    /// Branch when `ToBoolean(a)`.
    #[op(code = 0x23e, fmt = B, ext = J, feedback = TypeHistory, asm = "jt", args = [reg, none, off])]
    JumpIfTrue,
    /// Branch when `!ToBoolean(a)`.
    #[op(code = 0x23f, fmt = B, ext = J, feedback = TypeHistory, asm = "jf", args = [reg, none, off])]
    JumpIfFalse,
    /// Branch when `a === undefined`.
    #[op(code = 0x240, fmt = B, ext = J, asm = "jundef", args = [reg, none, off])]
    JumpIfUndefined,
    /// Branch when `a !== undefined`.
    #[op(code = 0x241, fmt = B, ext = J, asm = "jnotundef", args = [reg, none, off])]
    JumpIfNotUndefined,
    /// Branch when `a === null`.
    #[op(code = 0x242, fmt = B, ext = J, asm = "jnull", args = [reg, none, off])]
    JumpIfNull,
    /// Branch when `a !== null`.
    #[op(code = 0x243, fmt = B, ext = J, asm = "jnotnull", args = [reg, none, off])]
    JumpIfNotNull,
    /// Branch when `a == null`.
    #[op(code = 0x244, fmt = B, ext = J, asm = "jnullish", args = [reg, none, off])]
    JumpIfNullish,
    /// Branch when `a != null`.
    #[op(code = 0x245, fmt = B, ext = J, asm = "jnotnullish", args = [reg, none, off])]
    JumpIfNotNullish,
    /// Branch when `a is an object`.
    #[op(code = 0x246, fmt = B, ext = J, asm = "jreceiver", args = [reg, none, off])]
    JumpIfReceiver,
    // ---- J: calls and construction ----
    /// `base = (base + 1).name(args…)`, `argc` arguments.
    #[op(code = 0x247, fmt = R, ext = J, feedback = Call, safepoint, asm = "call.named", args = [pool, count, reg])]
    CallNamed,
    /// `base = name(args…)` with receiver `undefined`.
    #[op(code = 0x248, fmt = R, ext = J, feedback = Call, safepoint, asm = "call.global", args = [pool, count, reg])]
    CallGlobal,
    /// `d = base(base + 1, args…)`, the last argument spread.
    #[op(code = 0x249, fmt = R, ext = J, safepoint, asm = "call.spread", args = [reg, count, reg])]
    CallSpread,
    /// `d = new base(args…)`, new.target in `base + 1`.
    #[op(code = 0x24a, fmt = R, ext = J, feedback = Call, safepoint, asm = "new", args = [reg, count, reg])]
    Construct,
    /// `d = new base(args…)`, the last argument spread, new.target in `base + 1`.
    #[op(code = 0x24b, fmt = R, ext = J, safepoint, asm = "new.spread", args = [reg, count, reg])]
    ConstructSpread,
    /// `d = new base(…the current arguments)`, new.target in `base + 1`.
    #[op(code = 0x24c, fmt = R, ext = J, safepoint, asm = "new.fwd", args = [reg, none, reg])]
    ConstructForward,
    /// `d + 1 = ` the first non-default base constructor of `a`, or the instance it constructed for new.target `b`;
    /// `d = ` whether it constructed.
    #[op(code = 0x24d, fmt = R, ext = J, safepoint, asm = "ctor.find")]
    FindConstructor,
    /// Runtime function `id` with `argc` arguments from `base`; results into `base…`.
    #[op(code = 0x24e, fmt = R, ext = J, safepoint, asm = "call.rt", args = [count, count, reg])]
    CallRuntime,
    /// Intrinsic `id` with `argc` arguments from `base`; result into `base`.
    #[op(code = 0x24f, fmt = R, ext = J, safepoint, asm = "call.intr", args = [count, count, reg])]
    CallIntrinsic,
    /// Native-context function `id` with `argc` arguments from `base`; result into `base`.
    #[op(code = 0x250, fmt = R, ext = J, safepoint, asm = "call.jsrt", args = [count, count, reg])]
    CallJsRuntime,
    // ---- J: iteration and generators ----
    /// `d = a[Symbol.iterator]()`.
    #[op(code = 0x251, fmt = R, ext = J, feedback = Call, safepoint, asm = "iter", args = [reg, reg, none])]
    GetIterator,
    /// `d = ` the enumeration of `a`.
    #[op(code = 0x252, fmt = R, ext = J, safepoint, asm = "forin.enum", args = [reg, reg, none])]
    ForInEnumerate,
    /// `d, d + 1, d + 2 = ` cache type, cache array and length of enumeration `a`.
    #[op(code = 0x253, fmt = R, ext = J, asm = "forin.prep", args = [reg, reg, none])]
    ForInPrepare,
    /// `d = ` the next key of receiver `a` with the state at `b…` (`b + 3` is the index).
    #[op(code = 0x254, fmt = R, ext = J, feedback = Property, safepoint, asm = "forin.next")]
    ForInNext,
    /// Branch when the index `a` reached the length `b`.
    #[op(code = 0x255, fmt = B, ext = J, asm = "jforin.done")]
    JumpIfForInDone,
    /// Suspend generator `a`, saving `r0…r(n-1)`, and return `d` to its caller; resumes after this instruction.
    #[op(code = 0x256, fmt = R, ext = J, safepoint, asm = "gen.suspend", args = [reg, reg, count])]
    SuspendGenerator,
    /// Restore `r0…r(n-1)` out of generator `a`, then `d = ` the value it was resumed with.
    #[op(code = 0x257, fmt = R, ext = J, asm = "gen.resume", args = [reg, reg, count])]
    ResumeGenerator,
    /// Jump through table `#k` by the state of generator `a`; a new generator falls through.
    #[op(code = 0x258, fmt = I, ext = J, asm = "gen.switch", args = [none, reg, pool])]
    GeneratorSwitch,
    // ---- J: exceptions ----
    /// Throw `a`.
    #[op(code = 0x259, fmt = R, ext = J, safepoint, wasm = 0x8, asm = "throw", args = [none, reg, none])]
    Throw,
    /// Rethrow `a`, keeping its message.
    #[op(code = 0x25a, fmt = R, ext = J, safepoint, asm = "rethrow", args = [none, reg, none])]
    ReThrow,
    /// `d = ` the pending message; the pending message becomes `a`.
    #[op(code = 0x25b, fmt = R, ext = J, asm = "msg.swap", args = [reg, reg, none])]
    SwapPendingMessage,
    /// `d = ` the context closure `a` was created in.
    #[op(code = 0x25c, fmt = R, ext = J, asm = "ctx.of", args = [reg, reg, none])]
    ContextOf,
    /// Define own property `a[b] = d` and name the function `d` after `b` (a class field).
    #[op(code = 0x25d, fmt = R, ext = J, feedback = Property, safepoint, asm = "def.keyed.name")]
    DefineKeyedNamed,
    /// Global `#name = d` in sloppy code: an undeclared name becomes a property of the global object.
    #[op(code = 0x25e, fmt = U, ext = J, feedback = Global, safepoint, asm = "st.global.sloppy", args = [reg, pool])]
    StoreGlobalSloppy,
    /// `a.name = d` in sloppy code: a failed assignment is ignored.
    #[op(code = 0x25f, fmt = I, ext = J, feedback = Property, safepoint, asm = "set.named.sloppy", args = [reg, reg, pool])]
    SetNamedSloppy,
    /// `a[b] = d` in sloppy code: a failed assignment is ignored.
    #[op(code = 0x260, fmt = R, ext = J, feedback = Property, safepoint, asm = "set.keyed.sloppy")]
    SetKeyedSloppy,
    /// Annex B.3.3: the function `d` is copied to the `var` named `#name` of the function or eval scope nearest to
    /// context `a`.
    #[op(code = 0x261, fmt = I, ext = J, safepoint, asm = "st.lookup.hoist", args = [reg, reg, pool])]
    StoreLookupHoisting,
    /// Initializes the dynamically scoped `this`, looked up from context `a`, with `d` (`super()` in a direct eval).
    #[op(code = 0x262, fmt = R, ext = J, safepoint, asm = "st.lookup.this", args = [reg, reg, none])]
    InitializeLookupThis,
    /// `d = ` the next value of the iterator record `a`, and `b = ` whether it is done instead. If its `next` method is not one of
    /// the engine's own, `b = undefined` only, and the method has to be called.
    #[op(code = 0x263, fmt = R, ext = J, safepoint, asm = "iter.next")]
    IteratorNext,
    /// The iterator record `d` of `a`: `d = a[Symbol.iterator]()` and `d + 3 = undefined`; or, if `a` is an array and nothing shows
    /// that no iterator was made, `d = a` and `d + 3 = 0`, the index of the next element. If `b` is 1, not a register, it is for an array that
    /// nobody made: `d` gets the prototype of arrays, or `d + 3 = undefined` if one has to be made.
    #[op(code = 0x264, fmt = R, ext = J, safepoint, asm = "iter.start", args = [reg, reg, imm])]
    IteratorStart,
    /// `d = ` the `return` method of the iterator record `a`, which goes through an array. If there is one, the record gets its iterator. If
    /// `a + 1` is a number, that many registers before the record have the elements of the array.
    #[op(code = 0x265, fmt = R, ext = J, safepoint, asm = "iter.return", args = [reg, reg, none])]
    IteratorReturn,
    // ---- F: f64: guarded speculates numbers (the next step after int32), raw is f64 ----
    /// `d = a + b`.
    #[op(code = 0x600, fmt = R, ext = F, wasm = 0xa0, asm = "fadd")]
    FAdd,
    /// `d = a - b`.
    #[op(code = 0x601, fmt = R, ext = F, wasm = 0xa1, asm = "fsub")]
    FSub,
    /// `d = a * b`.
    #[op(code = 0x602, fmt = R, ext = F, wasm = 0xa2, asm = "fmul")]
    FMul,
    /// `d = a / b` (generic is JS `/`).
    #[op(code = 0x603, fmt = R, ext = F, wasm = 0xa3, asm = "fdiv")]
    FDiv,
    /// `d = fmin(a, b)` on f64.
    #[op(code = 0x605, fmt = R, ext = F, wasm = 0xa4, asm = "fmin")]
    FMin,
    /// `d = fmax(a, b)` on f64.
    #[op(code = 0x606, fmt = R, ext = F, wasm = 0xa5, asm = "fmax")]
    FMax,
    /// `d = fcopysign(a, b)` on f64.
    #[op(code = 0x607, fmt = R, ext = F, wasm = 0xa6, asm = "fcopysign")]
    FCopySign,
    /// `d = -a` on numbers.
    #[op(code = 0x608, fmt = R, ext = F, wasm = 0x9a, asm = "fneg", args = [reg, reg, none])]
    FNeg,
    /// `d = fabs(a)` on f64.
    #[op(code = 0x609, fmt = R, ext = F, wasm = 0x99, asm = "fabs", args = [reg, reg, none])]
    FAbs,
    /// `d = fceil(a)` on f64.
    #[op(code = 0x60a, fmt = R, ext = F, wasm = 0x9b, asm = "fceil", args = [reg, reg, none])]
    FCeil,
    /// `d = ffloor(a)` on f64.
    #[op(code = 0x60b, fmt = R, ext = F, wasm = 0x9c, asm = "ffloor", args = [reg, reg, none])]
    FFloor,
    /// `d = ftrunc(a)` on f64.
    #[op(code = 0x60c, fmt = R, ext = F, wasm = 0x9d, asm = "ftrunc", args = [reg, reg, none])]
    FTrunc,
    /// `d = fnearest(a)` on f64.
    #[op(code = 0x60d, fmt = R, ext = F, wasm = 0x9e, asm = "fnearest", args = [reg, reg, none])]
    FNearest,
    /// `d = fsqrt(a)` on f64.
    #[op(code = 0x60e, fmt = R, ext = F, wasm = 0x9f, asm = "fsqrt", args = [reg, reg, none])]
    FSqrt,
    /// `d = a == b` on numbers.
    #[op(code = 0x60f, fmt = R, ext = F, wasm = 0x61, asm = "feq")]
    FEq,
    /// `d = a != b` on numbers.
    #[op(code = 0x610, fmt = R, ext = F, wasm = 0x62, asm = "fne")]
    FNe,
    /// `d = a < b` on numbers.
    #[op(code = 0x611, fmt = R, ext = F, wasm = 0x63, asm = "flt")]
    FLt,
    /// `d = a <= b` on numbers.
    #[op(code = 0x612, fmt = R, ext = F, wasm = 0x65, asm = "fle")]
    FLe,
    /// `d = a > b` on numbers.
    #[op(code = 0x613, fmt = R, ext = F, wasm = 0x64, asm = "fgt")]
    FGt,
    /// `d = a >= b` on numbers.
    #[op(code = 0x614, fmt = R, ext = F, wasm = 0x66, asm = "fge")]
    FGe,
    // ---- F: f32, raw only ----
    /// `d = fadd32(a, b)`.
    #[op(code = 0x61b, fmt = R, ext = F, wasm = 0x92, asm = "fadd32")]
    F32Add,
    /// `d = fsub32(a, b)`.
    #[op(code = 0x61c, fmt = R, ext = F, wasm = 0x93, asm = "fsub32")]
    F32Sub,
    /// `d = fmul32(a, b)`.
    #[op(code = 0x61d, fmt = R, ext = F, wasm = 0x94, asm = "fmul32")]
    F32Mul,
    /// `d = fdiv32(a, b)`.
    #[op(code = 0x61e, fmt = R, ext = F, wasm = 0x95, asm = "fdiv32")]
    F32Div,
    /// `d = fmin32(a, b)`.
    #[op(code = 0x61f, fmt = R, ext = F, wasm = 0x96, asm = "fmin32")]
    F32Min,
    /// `d = fmax32(a, b)`.
    #[op(code = 0x620, fmt = R, ext = F, wasm = 0x97, asm = "fmax32")]
    F32Max,
    /// `d = fcopysign32(a, b)`.
    #[op(code = 0x621, fmt = R, ext = F, wasm = 0x98, asm = "fcopysign32")]
    F32CopySign,
    /// `d = feq32(a, b)`.
    #[op(code = 0x622, fmt = R, ext = F, wasm = 0x5b, asm = "feq32")]
    F32Eq,
    /// `d = fne32(a, b)`.
    #[op(code = 0x623, fmt = R, ext = F, wasm = 0x5c, asm = "fne32")]
    F32Ne,
    /// `d = flt32(a, b)`.
    #[op(code = 0x624, fmt = R, ext = F, wasm = 0x5d, asm = "flt32")]
    F32Lt,
    /// `d = fle32(a, b)`.
    #[op(code = 0x625, fmt = R, ext = F, wasm = 0x5f, asm = "fle32")]
    F32Le,
    /// `d = fgt32(a, b)`.
    #[op(code = 0x626, fmt = R, ext = F, wasm = 0x5e, asm = "fgt32")]
    F32Gt,
    /// `d = fge32(a, b)`.
    #[op(code = 0x627, fmt = R, ext = F, wasm = 0x60, asm = "fge32")]
    F32Ge,
    /// `d = fneg32(a)`.
    #[op(code = 0x628, fmt = R, ext = F, wasm = 0x8c, asm = "fneg32", args = [reg, reg, none])]
    F32Neg,
    /// `d = fabs32(a)`.
    #[op(code = 0x629, fmt = R, ext = F, wasm = 0x8b, asm = "fabs32", args = [reg, reg, none])]
    F32Abs,
    /// `d = fceil32(a)`.
    #[op(code = 0x62a, fmt = R, ext = F, wasm = 0x8d, asm = "fceil32", args = [reg, reg, none])]
    F32Ceil,
    /// `d = ffloor32(a)`.
    #[op(code = 0x62b, fmt = R, ext = F, wasm = 0x8e, asm = "ffloor32", args = [reg, reg, none])]
    F32Floor,
    /// `d = ftrunc32(a)`.
    #[op(code = 0x62c, fmt = R, ext = F, wasm = 0x8f, asm = "ftrunc32", args = [reg, reg, none])]
    F32Trunc,
    /// `d = fnearest32(a)`.
    #[op(code = 0x62d, fmt = R, ext = F, wasm = 0x90, asm = "fnearest32", args = [reg, reg, none])]
    F32Nearest,
    /// `d = fsqrt32(a)`.
    #[op(code = 0x62e, fmt = R, ext = F, wasm = 0x91, asm = "fsqrt32", args = [reg, reg, none])]
    F32Sqrt,
    // ---- F: conversions, raw only ----
    /// `d = cvt.i32.f32.s(a)` (traps when out of range).
    #[op(code = 0x62f, fmt = R, ext = F, wasm = 0xa8, asm = "cvt.i32.f32.s", args = [reg, reg, none])]
    I32SConvertF32,
    /// `d = cvt.i32.f32.u(a)` (traps when out of range).
    #[op(code = 0x630, fmt = R, ext = F, wasm = 0xa9, asm = "cvt.i32.f32.u", args = [reg, reg, none])]
    I32UConvertF32,
    /// `d = cvt.i32.f64.s(a)` (traps when out of range).
    #[op(code = 0x631, fmt = R, ext = F, wasm = 0xaa, asm = "cvt.i32.f64.s", args = [reg, reg, none])]
    I32SConvertF64,
    /// `d = cvt.i32.f64.u(a)` (traps when out of range).
    #[op(code = 0x632, fmt = R, ext = F, wasm = 0xab, asm = "cvt.i32.f64.u", args = [reg, reg, none])]
    I32UConvertF64,
    /// `d = cvt.i64.f32.s(a)` (traps when out of range).
    #[op(code = 0x633, fmt = R, ext = F, wasm = 0xae, asm = "cvt.i64.f32.s", args = [reg, reg, none])]
    I64SConvertF32,
    /// `d = cvt.i64.f32.u(a)` (traps when out of range).
    #[op(code = 0x634, fmt = R, ext = F, wasm = 0xaf, asm = "cvt.i64.f32.u", args = [reg, reg, none])]
    I64UConvertF32,
    /// `d = cvt.i64.f64.s(a)` (traps when out of range).
    #[op(code = 0x635, fmt = R, ext = F, wasm = 0xb0, asm = "cvt.i64.f64.s", args = [reg, reg, none])]
    I64SConvertF64,
    /// `d = cvt.i64.f64.u(a)` (traps when out of range).
    #[op(code = 0x636, fmt = R, ext = F, wasm = 0xb1, asm = "cvt.i64.f64.u", args = [reg, reg, none])]
    I64UConvertF64,
    /// `d = cvt.sat.i32.f32.s(a)`.
    #[op(code = 0x637, fmt = R, ext = F, wasm = 0xfc_0000, asm = "cvt.sat.i32.f32.s", args = [reg, reg, none])]
    I32SConvertSatF32,
    /// `d = cvt.sat.i32.f32.u(a)`.
    #[op(code = 0x638, fmt = R, ext = F, wasm = 0xfc_0001, asm = "cvt.sat.i32.f32.u", args = [reg, reg, none])]
    I32UConvertSatF32,
    /// `d = cvt.sat.i32.f64.s(a)`.
    #[op(code = 0x639, fmt = R, ext = F, wasm = 0xfc_0002, asm = "cvt.sat.i32.f64.s", args = [reg, reg, none])]
    I32SConvertSatF64,
    /// `d = cvt.sat.i32.f64.u(a)`.
    #[op(code = 0x63a, fmt = R, ext = F, wasm = 0xfc_0003, asm = "cvt.sat.i32.f64.u", args = [reg, reg, none])]
    I32UConvertSatF64,
    /// `d = cvt.sat.i64.f32.s(a)`.
    #[op(code = 0x63b, fmt = R, ext = F, wasm = 0xfc_0004, asm = "cvt.sat.i64.f32.s", args = [reg, reg, none])]
    I64SConvertSatF32,
    /// `d = cvt.sat.i64.f32.u(a)`.
    #[op(code = 0x63c, fmt = R, ext = F, wasm = 0xfc_0005, asm = "cvt.sat.i64.f32.u", args = [reg, reg, none])]
    I64UConvertSatF32,
    /// `d = cvt.sat.i64.f64.s(a)`.
    #[op(code = 0x63d, fmt = R, ext = F, wasm = 0xfc_0006, asm = "cvt.sat.i64.f64.s", args = [reg, reg, none])]
    I64SConvertSatF64,
    /// `d = cvt.sat.i64.f64.u(a)`.
    #[op(code = 0x63e, fmt = R, ext = F, wasm = 0xfc_0007, asm = "cvt.sat.i64.f64.u", args = [reg, reg, none])]
    I64UConvertSatF64,
    /// `d = cvt.f32.i32.s(a)`.
    #[op(code = 0x63f, fmt = R, ext = F, wasm = 0xb2, asm = "cvt.f32.i32.s", args = [reg, reg, none])]
    F32SConvertI32,
    /// `d = cvt.f32.i32.u(a)`.
    #[op(code = 0x640, fmt = R, ext = F, wasm = 0xb3, asm = "cvt.f32.i32.u", args = [reg, reg, none])]
    F32UConvertI32,
    /// `d = cvt.f32.i64.s(a)`.
    #[op(code = 0x641, fmt = R, ext = F, wasm = 0xb4, asm = "cvt.f32.i64.s", args = [reg, reg, none])]
    F32SConvertI64,
    /// `d = cvt.f32.i64.u(a)`.
    #[op(code = 0x642, fmt = R, ext = F, wasm = 0xb5, asm = "cvt.f32.i64.u", args = [reg, reg, none])]
    F32UConvertI64,
    /// `d = cvt.f64.i32.s(a)`.
    #[op(code = 0x643, fmt = R, ext = F, wasm = 0xb7, asm = "cvt.f64.i32.s", args = [reg, reg, none])]
    F64SConvertI32,
    /// `d = cvt.f64.i32.u(a)`.
    #[op(code = 0x644, fmt = R, ext = F, wasm = 0xb8, asm = "cvt.f64.i32.u", args = [reg, reg, none])]
    F64UConvertI32,
    /// `d = cvt.f64.i64.s(a)`.
    #[op(code = 0x645, fmt = R, ext = F, wasm = 0xb9, asm = "cvt.f64.i64.s", args = [reg, reg, none])]
    F64SConvertI64,
    /// `d = cvt.f64.i64.u(a)`.
    #[op(code = 0x646, fmt = R, ext = F, wasm = 0xba, asm = "cvt.f64.i64.u", args = [reg, reg, none])]
    F64UConvertI64,
    /// `d = cvt.f32.f64(a)`.
    #[op(code = 0x647, fmt = R, ext = F, wasm = 0xb6, asm = "cvt.f32.f64", args = [reg, reg, none])]
    F32ConvertF64,
    /// `d = cvt.f64.f32(a)`.
    #[op(code = 0x648, fmt = R, ext = F, wasm = 0xbb, asm = "cvt.f64.f32", args = [reg, reg, none])]
    F64ConvertF32,
    /// `d = bits.i32.f32(a)`.
    #[op(code = 0x649, fmt = R, ext = F, wasm = 0xbc, asm = "bits.i32.f32", args = [reg, reg, none])]
    I32ReinterpretF32,
    /// `d = bits.i64.f64(a)`.
    #[op(code = 0x64a, fmt = R, ext = F, wasm = 0xbd, asm = "bits.i64.f64", args = [reg, reg, none])]
    I64ReinterpretF64,
    /// `d = bits.f32.i32(a)`.
    #[op(code = 0x64b, fmt = R, ext = F, wasm = 0xbe, asm = "bits.f32.i32", args = [reg, reg, none])]
    F32ReinterpretI32,
    /// `d = bits.f64.i64(a)`.
    #[op(code = 0x64c, fmt = R, ext = F, wasm = 0xbf, asm = "bits.f64.i64", args = [reg, reg, none])]
    F64ReinterpretI64,
    // ---- M: linear memory 0: `d` and address `a`, plus an unsigned offset `n`; other memories and large offsets use `mem.ld` / `mem.st` ----
    /// `d = ld.i32 [a + n]`.
    #[op(code = 0x800, fmt = I, ext = M, wasm = 0x28, asm = "ld.i32", args = [reg, reg, count])]
    I32Load,
    /// `d = ld.i64 [a + n]`.
    #[op(code = 0x801, fmt = I, ext = M, wasm = 0x29, asm = "ld.i64", args = [reg, reg, count])]
    I64Load,
    /// `d = ld.f32 [a + n]`.
    #[op(code = 0x802, fmt = I, ext = M, wasm = 0x2a, asm = "ld.f32", args = [reg, reg, count])]
    F32Load,
    /// `d = ld.f64 [a + n]`.
    #[op(code = 0x803, fmt = I, ext = M, wasm = 0x2b, asm = "ld.f64", args = [reg, reg, count])]
    F64Load,
    /// `d = ld.i32.8s [a + n]`.
    #[op(code = 0x804, fmt = I, ext = M, wasm = 0x2c, asm = "ld.i32.8s", args = [reg, reg, count])]
    I32Load8S,
    /// `d = ld.i32.8u [a + n]`.
    #[op(code = 0x805, fmt = I, ext = M, wasm = 0x2d, asm = "ld.i32.8u", args = [reg, reg, count])]
    I32Load8U,
    /// `d = ld.i32.16s [a + n]`.
    #[op(code = 0x806, fmt = I, ext = M, wasm = 0x2e, asm = "ld.i32.16s", args = [reg, reg, count])]
    I32Load16S,
    /// `d = ld.i32.16u [a + n]`.
    #[op(code = 0x807, fmt = I, ext = M, wasm = 0x2f, asm = "ld.i32.16u", args = [reg, reg, count])]
    I32Load16U,
    /// `d = ld.i64.8s [a + n]`.
    #[op(code = 0x808, fmt = I, ext = M, wasm = 0x30, asm = "ld.i64.8s", args = [reg, reg, count])]
    I64Load8S,
    /// `d = ld.i64.8u [a + n]`.
    #[op(code = 0x809, fmt = I, ext = M, wasm = 0x31, asm = "ld.i64.8u", args = [reg, reg, count])]
    I64Load8U,
    /// `d = ld.i64.16s [a + n]`.
    #[op(code = 0x80a, fmt = I, ext = M, wasm = 0x32, asm = "ld.i64.16s", args = [reg, reg, count])]
    I64Load16S,
    /// `d = ld.i64.16u [a + n]`.
    #[op(code = 0x80b, fmt = I, ext = M, wasm = 0x33, asm = "ld.i64.16u", args = [reg, reg, count])]
    I64Load16U,
    /// `d = ld.i64.32s [a + n]`.
    #[op(code = 0x80c, fmt = I, ext = M, wasm = 0x34, asm = "ld.i64.32s", args = [reg, reg, count])]
    I64Load32S,
    /// `d = ld.i64.32u [a + n]`.
    #[op(code = 0x80d, fmt = I, ext = M, wasm = 0x35, asm = "ld.i64.32u", args = [reg, reg, count])]
    I64Load32U,
    /// `st.i32 [a + n] = d`.
    #[op(code = 0x80e, fmt = I, ext = M, wasm = 0x36, asm = "st.i32", args = [reg, reg, count])]
    I32Store,
    /// `st.i64 [a + n] = d`.
    #[op(code = 0x80f, fmt = I, ext = M, wasm = 0x37, asm = "st.i64", args = [reg, reg, count])]
    I64Store,
    /// `st.f32 [a + n] = d`.
    #[op(code = 0x810, fmt = I, ext = M, wasm = 0x38, asm = "st.f32", args = [reg, reg, count])]
    F32Store,
    /// `st.f64 [a + n] = d`.
    #[op(code = 0x811, fmt = I, ext = M, wasm = 0x39, asm = "st.f64", args = [reg, reg, count])]
    F64Store,
    /// `st.i32.8 [a + n] = d`.
    #[op(code = 0x812, fmt = I, ext = M, wasm = 0x3a, asm = "st.i32.8", args = [reg, reg, count])]
    I32Store8,
    /// `st.i32.16 [a + n] = d`.
    #[op(code = 0x813, fmt = I, ext = M, wasm = 0x3b, asm = "st.i32.16", args = [reg, reg, count])]
    I32Store16,
    /// `st.i64.8 [a + n] = d`.
    #[op(code = 0x814, fmt = I, ext = M, wasm = 0x3c, asm = "st.i64.8", args = [reg, reg, count])]
    I64Store8,
    /// `st.i64.16 [a + n] = d`.
    #[op(code = 0x815, fmt = I, ext = M, wasm = 0x3d, asm = "st.i64.16", args = [reg, reg, count])]
    I64Store16,
    /// `st.i64.32 [a + n] = d`.
    #[op(code = 0x816, fmt = I, ext = M, wasm = 0x3e, asm = "st.i64.32", args = [reg, reg, count])]
    I64Store32,
    /// `d = ` load `[a + offset]` by memory argument `#k` (kind, memory, offset).
    #[op(code = 0x817, fmt = I, ext = M, asm = "mem.ld", args = [reg, reg, pool])]
    MemLoad,
    /// Store `d` to `[a + offset]` by memory argument `#k`.
    #[op(code = 0x818, fmt = I, ext = M, asm = "mem.st", args = [reg, reg, pool])]
    MemStore,
    /// `d = ` the size of memory `m` in pages.
    #[op(code = 0x819, fmt = U, ext = M, wasm = 0x3f, asm = "mem.size", args = [reg, count])]
    MemorySize,
    /// `d = ` grow memory `m` by `a` pages.
    #[op(code = 0x81a, fmt = I, ext = M, safepoint, wasm = 0x40, asm = "mem.grow", args = [reg, reg, count])]
    MemoryGrow,
    /// Fill memory `m`: destination, value and length from `base`.
    #[op(code = 0x81b, fmt = R, ext = M, wasm = 0xfc_000b, asm = "mem.fill", args = [count, none, reg])]
    MemoryFill,
    /// Copy from memory `s` to memory `m`: destination, source and length from `base`.
    #[op(code = 0x81c, fmt = R, ext = M, wasm = 0xfc_000a, asm = "mem.copy", args = [count, count, reg])]
    MemoryCopy,
    /// Copy data segment `s` into memory `m`: destination, source and length from `base`.
    #[op(code = 0x81d, fmt = R, ext = M, wasm = 0xfc_0008, asm = "mem.init", args = [count, count, reg])]
    MemoryInit,
    /// Drop data segment `s`.
    #[op(code = 0x81e, fmt = U, ext = M, wasm = 0xfc_0009, asm = "data.drop", args = [none, count])]
    DataDrop,
    // ---- M: tables and globals ----
    /// `d = ` table `t`[`a`].
    #[op(code = 0x81f, fmt = I, ext = M, wasm = 0x25, asm = "tbl.get", args = [reg, reg, count])]
    TableGet,
    /// Table `t`[`a`] `= d`.
    #[op(code = 0x820, fmt = I, ext = M, wasm = 0x26, asm = "tbl.set", args = [reg, reg, count])]
    TableSet,
    /// `d = ` the size of table `t`.
    #[op(code = 0x821, fmt = U, ext = M, wasm = 0xfc_0010, asm = "tbl.size", args = [reg, count])]
    TableSize,
    /// `d = ` grow table `t` by `a` entries initialized to `d`.
    #[op(code = 0x822, fmt = I, ext = M, safepoint, wasm = 0xfc_000f, asm = "tbl.grow", args = [reg, reg, count])]
    TableGrow,
    /// Fill table `t`: index, value and count from `base`.
    #[op(code = 0x823, fmt = R, ext = M, wasm = 0xfc_0011, asm = "tbl.fill", args = [count, none, reg])]
    TableFill,
    /// Copy from table `s` to table `t`: destination, source and count from `base`.
    #[op(code = 0x824, fmt = R, ext = M, wasm = 0xfc_000e, asm = "tbl.copy", args = [count, count, reg])]
    TableCopy,
    /// Copy element segment `s` into table `t`: destination, source and count from `base`.
    #[op(code = 0x825, fmt = R, ext = M, wasm = 0xfc_000c, asm = "tbl.init", args = [count, count, reg])]
    TableInit,
    /// Drop element segment `s`.
    #[op(code = 0x826, fmt = U, ext = M, wasm = 0xfc_000d, asm = "elem.drop", args = [none, count])]
    ElemDrop,
    /// `d = ` WebAssembly global `g`.
    #[op(code = 0x827, fmt = U, ext = M, wasm = 0x23, asm = "gl.get", args = [reg, count])]
    GlobalGet,
    /// WebAssembly global `g = d`.
    #[op(code = 0x828, fmt = U, ext = M, wasm = 0x24, asm = "gl.set", args = [reg, count])]
    GlobalSet,
    // ---- G: references ----
    /// `d = ` the null reference of heap type `#k`.
    #[op(code = 0xa00, fmt = U, ext = G, wasm = 0xd0, asm = "ref.null", args = [reg, pool])]
    RefNull,
    /// `d = a` is null.
    #[op(code = 0xa01, fmt = R, ext = G, wasm = 0xd1, asm = "ref.isnull", args = [reg, reg, none])]
    RefIsNull,
    /// `d = ` a reference to function `f`.
    #[op(code = 0xa02, fmt = U, ext = G, safepoint, wasm = 0xd2, asm = "ref.func", args = [reg, count])]
    RefFunc,
    /// `d = a`, trapping on null.
    #[op(code = 0xa03, fmt = R, ext = G, wasm = 0xd4, asm = "ref.asnonnull", args = [reg, reg, none])]
    RefAsNonNull,
    /// `d = a == b` by identity.
    #[op(code = 0xa04, fmt = R, ext = G, wasm = 0xd3, asm = "ref.eq")]
    RefEq,
    /// `d = a` is a `#k`.
    #[op(code = 0xa05, fmt = I, ext = G, wasm = 0xfb_0014, asm = "ref.test", args = [reg, reg, pool])]
    RefTest,
    /// `d = a` is null or a `#k`.
    #[op(code = 0xa06, fmt = I, ext = G, wasm = 0xfb_0015, asm = "ref.test.null", args = [reg, reg, pool])]
    RefTestNull,
    /// `d = a` as a `#k`, trapping otherwise.
    #[op(code = 0xa07, fmt = I, ext = G, wasm = 0xfb_0016, asm = "ref.cast", args = [reg, reg, pool])]
    RefCast,
    /// `d = a` as a nullable `#k`.
    #[op(code = 0xa08, fmt = I, ext = G, wasm = 0xfb_0017, asm = "ref.cast.null", args = [reg, reg, pool])]
    RefCastNull,
    /// Branch when `a` is null.
    #[op(code = 0xa09, fmt = B, ext = G, wasm = 0xd5, asm = "br.null", args = [reg, none, off])]
    BrOnNull,
    /// Branch when `a` is not null.
    #[op(code = 0xa0a, fmt = B, ext = G, wasm = 0xd6, asm = "br.nonnull", args = [reg, none, off])]
    BrOnNonNull,
    /// Branch when `a` casts by `#k` (source and target types).
    #[op(code = 0xa0b, fmt = B, ext = G, wasm = 0xfb_0018, asm = "br.cast", args = [reg, pool, off])]
    BrOnCast,
    /// Branch when `a` does not cast by `#k`.
    #[op(code = 0xa0c, fmt = B, ext = G, wasm = 0xfb_0019, asm = "br.castfail", args = [reg, pool, off])]
    BrOnCastFail,
    /// `d = a` as anyref.
    #[op(code = 0xa0d, fmt = R, ext = G, wasm = 0xfb_001a, asm = "any.convert.extern", args = [reg, reg, none])]
    AnyConvertExtern,
    /// `d = a` as externref.
    #[op(code = 0xa0e, fmt = R, ext = G, wasm = 0xfb_001b, asm = "extern.convert.any", args = [reg, reg, none])]
    ExternConvertAny,
    /// `d = ` an i31 of `a`.
    #[op(code = 0xa0f, fmt = R, ext = G, wasm = 0xfb_001c, asm = "ref.i31", args = [reg, reg, none])]
    RefI31,
    /// `d = ` i31 `a`, sign-extended.
    #[op(code = 0xa10, fmt = R, ext = G, wasm = 0xfb_001d, asm = "i31.get.s", args = [reg, reg, none])]
    I31GetS,
    /// `d = ` i31 `a`, zero-extended.
    #[op(code = 0xa11, fmt = R, ext = G, wasm = 0xfb_001e, asm = "i31.get.u", args = [reg, reg, none])]
    I31GetU,
    // ---- G: structs and arrays ----
    /// `base = ` a struct `#k` of the `n` fields from `base`.
    #[op(code = 0xa12, fmt = R, ext = G, safepoint, wasm = 0xfb_0000, asm = "struct.new", args = [pool, count, reg])]
    StructNew,
    /// `d = ` a default struct `#k`.
    #[op(code = 0xa13, fmt = U, ext = G, safepoint, wasm = 0xfb_0001, asm = "struct.new.default", args = [reg, pool])]
    StructNewDefault,
    /// `d = a`.field `n`.
    #[op(code = 0xa14, fmt = I, ext = G, wasm = 0xfb_0002, asm = "struct.get", args = [reg, reg, count])]
    StructGet,
    /// `d = a`.field `n`, packed, sign-extended.
    #[op(code = 0xa15, fmt = I, ext = G, wasm = 0xfb_0003, asm = "struct.get.s", args = [reg, reg, count])]
    StructGetS,
    /// `d = a`.field `n`, packed, zero-extended.
    #[op(code = 0xa16, fmt = I, ext = G, wasm = 0xfb_0004, asm = "struct.get.u", args = [reg, reg, count])]
    StructGetU,
    /// `a`.field `n = d`.
    #[op(code = 0xa17, fmt = I, ext = G, wasm = 0xfb_0005, asm = "struct.set", args = [reg, reg, count])]
    StructSet,
    /// `base = ` an array `#k` of length `base + 1` filled with `base`.
    #[op(code = 0xa18, fmt = R, ext = G, safepoint, wasm = 0xfb_0006, asm = "array.new", args = [pool, none, reg])]
    ArrayNew,
    /// `d = ` a default array `#k` of length `a`.
    #[op(code = 0xa19, fmt = I, ext = G, safepoint, wasm = 0xfb_0007, asm = "array.new.default", args = [reg, reg, pool])]
    ArrayNewDefault,
    /// `base = ` an array `#k` of the `n` values from `base`.
    #[op(code = 0xa1a, fmt = R, ext = G, safepoint, wasm = 0xfb_0008, asm = "array.new.fixed", args = [pool, count, reg])]
    ArrayNewFixed,
    /// `base = ` an array `#k` from data segment `s`: offset and length from `base`.
    #[op(code = 0xa1b, fmt = R, ext = G, safepoint, wasm = 0xfb_0009, asm = "array.new.data", args = [pool, count, reg])]
    ArrayNewData,
    /// `base = ` an array `#k` from element segment `s`: offset and length from `base`.
    #[op(code = 0xa1c, fmt = R, ext = G, safepoint, wasm = 0xfb_000a, asm = "array.new.elem", args = [pool, count, reg])]
    ArrayNewElem,
    /// `d = a[b]`.
    #[op(code = 0xa1d, fmt = R, ext = G, wasm = 0xfb_000b, asm = "array.get")]
    ArrayGet,
    /// `d = a[b]`, packed, sign-extended.
    #[op(code = 0xa1e, fmt = R, ext = G, wasm = 0xfb_000c, asm = "array.get.s")]
    ArrayGetS,
    /// `d = a[b]`, packed, zero-extended.
    #[op(code = 0xa1f, fmt = R, ext = G, wasm = 0xfb_000d, asm = "array.get.u")]
    ArrayGetU,
    /// `a[b] = d` in strict code.
    #[op(code = 0xa20, fmt = R, ext = G, wasm = 0xfb_000e, asm = "array.set")]
    ArraySet,
    /// `d = ` the length of array `a`.
    #[op(code = 0xa21, fmt = R, ext = G, wasm = 0xfb_000f, asm = "array.len", args = [reg, reg, none])]
    ArrayLen,
    /// Fill an array: array, index, value and count from `base`.
    #[op(code = 0xa22, fmt = R, ext = G, wasm = 0xfb_0010, asm = "array.fill", args = [none, none, reg])]
    ArrayFill,
    /// Copy between arrays: destination, index, source, index and count from `base`.
    #[op(code = 0xa23, fmt = R, ext = G, wasm = 0xfb_0011, asm = "array.copy", args = [none, none, reg])]
    ArrayCopy,
    /// Copy data segment `s` into an array: array, index, offset and count from `base`.
    #[op(code = 0xa24, fmt = R, ext = G, wasm = 0xfb_0012, asm = "array.init.data", args = [count, none, reg])]
    ArrayInitData,
    /// Copy element segment `s` into an array: array, index, offset and count from `base`.
    #[op(code = 0xa25, fmt = R, ext = G, wasm = 0xfb_0013, asm = "array.init.elem", args = [count, none, reg])]
    ArrayInitElem,
    // ---- V: SIMD: a v128 is the register pair `r`, `r + 1`; every operand register names the first of its pair ----
    /// `d = i8x16.swizzle(a, b)`.
    #[op(code = 0xc00, fmt = R, ext = V, wasm = 0xfd_000e, asm = "i8x16.swizzle")]
    I8x16Swizzle,
    /// `d = i8x16.splat(a)`.
    #[op(code = 0xc01, fmt = R, ext = V, wasm = 0xfd_000f, asm = "i8x16.splat", args = [reg, reg, none])]
    I8x16Splat,
    /// `d = i16x8.splat(a)`.
    #[op(code = 0xc02, fmt = R, ext = V, wasm = 0xfd_0010, asm = "i16x8.splat", args = [reg, reg, none])]
    I16x8Splat,
    /// `d = i32x4.splat(a)`.
    #[op(code = 0xc03, fmt = R, ext = V, wasm = 0xfd_0011, asm = "i32x4.splat", args = [reg, reg, none])]
    I32x4Splat,
    /// `d = i64x2.splat(a)`.
    #[op(code = 0xc04, fmt = R, ext = V, wasm = 0xfd_0012, asm = "i64x2.splat", args = [reg, reg, none])]
    I64x2Splat,
    /// `d = f32x4.splat(a)`.
    #[op(code = 0xc05, fmt = R, ext = V, wasm = 0xfd_0013, asm = "f32x4.splat", args = [reg, reg, none])]
    F32x4Splat,
    /// `d = f64x2.splat(a)`.
    #[op(code = 0xc06, fmt = R, ext = V, wasm = 0xfd_0014, asm = "f64x2.splat", args = [reg, reg, none])]
    F64x2Splat,
    /// `d = i8x16.eq(a, b)`.
    #[op(code = 0xc07, fmt = R, ext = V, wasm = 0xfd_0023, asm = "i8x16.eq")]
    I8x16Eq,
    /// `d = i8x16.ne(a, b)`.
    #[op(code = 0xc08, fmt = R, ext = V, wasm = 0xfd_0024, asm = "i8x16.ne")]
    I8x16Ne,
    /// `d = i8x16.lts(a, b)`.
    #[op(code = 0xc09, fmt = R, ext = V, wasm = 0xfd_0025, asm = "i8x16.lts")]
    I8x16LtS,
    /// `d = i8x16.ltu(a, b)`.
    #[op(code = 0xc0a, fmt = R, ext = V, wasm = 0xfd_0026, asm = "i8x16.ltu")]
    I8x16LtU,
    /// `d = i8x16.gts(a, b)`.
    #[op(code = 0xc0b, fmt = R, ext = V, wasm = 0xfd_0027, asm = "i8x16.gts")]
    I8x16GtS,
    /// `d = i8x16.gtu(a, b)`.
    #[op(code = 0xc0c, fmt = R, ext = V, wasm = 0xfd_0028, asm = "i8x16.gtu")]
    I8x16GtU,
    /// `d = i8x16.les(a, b)`.
    #[op(code = 0xc0d, fmt = R, ext = V, wasm = 0xfd_0029, asm = "i8x16.les")]
    I8x16LeS,
    /// `d = i8x16.leu(a, b)`.
    #[op(code = 0xc0e, fmt = R, ext = V, wasm = 0xfd_002a, asm = "i8x16.leu")]
    I8x16LeU,
    /// `d = i8x16.ges(a, b)`.
    #[op(code = 0xc0f, fmt = R, ext = V, wasm = 0xfd_002b, asm = "i8x16.ges")]
    I8x16GeS,
    /// `d = i8x16.geu(a, b)`.
    #[op(code = 0xc10, fmt = R, ext = V, wasm = 0xfd_002c, asm = "i8x16.geu")]
    I8x16GeU,
    /// `d = i16x8.eq(a, b)`.
    #[op(code = 0xc11, fmt = R, ext = V, wasm = 0xfd_002d, asm = "i16x8.eq")]
    I16x8Eq,
    /// `d = i16x8.ne(a, b)`.
    #[op(code = 0xc12, fmt = R, ext = V, wasm = 0xfd_002e, asm = "i16x8.ne")]
    I16x8Ne,
    /// `d = i16x8.lts(a, b)`.
    #[op(code = 0xc13, fmt = R, ext = V, wasm = 0xfd_002f, asm = "i16x8.lts")]
    I16x8LtS,
    /// `d = i16x8.ltu(a, b)`.
    #[op(code = 0xc14, fmt = R, ext = V, wasm = 0xfd_0030, asm = "i16x8.ltu")]
    I16x8LtU,
    /// `d = i16x8.gts(a, b)`.
    #[op(code = 0xc15, fmt = R, ext = V, wasm = 0xfd_0031, asm = "i16x8.gts")]
    I16x8GtS,
    /// `d = i16x8.gtu(a, b)`.
    #[op(code = 0xc16, fmt = R, ext = V, wasm = 0xfd_0032, asm = "i16x8.gtu")]
    I16x8GtU,
    /// `d = i16x8.les(a, b)`.
    #[op(code = 0xc17, fmt = R, ext = V, wasm = 0xfd_0033, asm = "i16x8.les")]
    I16x8LeS,
    /// `d = i16x8.leu(a, b)`.
    #[op(code = 0xc18, fmt = R, ext = V, wasm = 0xfd_0034, asm = "i16x8.leu")]
    I16x8LeU,
    /// `d = i16x8.ges(a, b)`.
    #[op(code = 0xc19, fmt = R, ext = V, wasm = 0xfd_0035, asm = "i16x8.ges")]
    I16x8GeS,
    /// `d = i16x8.geu(a, b)`.
    #[op(code = 0xc1a, fmt = R, ext = V, wasm = 0xfd_0036, asm = "i16x8.geu")]
    I16x8GeU,
    /// `d = i32x4.eq(a, b)`.
    #[op(code = 0xc1b, fmt = R, ext = V, wasm = 0xfd_0037, asm = "i32x4.eq")]
    I32x4Eq,
    /// `d = i32x4.ne(a, b)`.
    #[op(code = 0xc1c, fmt = R, ext = V, wasm = 0xfd_0038, asm = "i32x4.ne")]
    I32x4Ne,
    /// `d = i32x4.lts(a, b)`.
    #[op(code = 0xc1d, fmt = R, ext = V, wasm = 0xfd_0039, asm = "i32x4.lts")]
    I32x4LtS,
    /// `d = i32x4.ltu(a, b)`.
    #[op(code = 0xc1e, fmt = R, ext = V, wasm = 0xfd_003a, asm = "i32x4.ltu")]
    I32x4LtU,
    /// `d = i32x4.gts(a, b)`.
    #[op(code = 0xc1f, fmt = R, ext = V, wasm = 0xfd_003b, asm = "i32x4.gts")]
    I32x4GtS,
    /// `d = i32x4.gtu(a, b)`.
    #[op(code = 0xc20, fmt = R, ext = V, wasm = 0xfd_003c, asm = "i32x4.gtu")]
    I32x4GtU,
    /// `d = i32x4.les(a, b)`.
    #[op(code = 0xc21, fmt = R, ext = V, wasm = 0xfd_003d, asm = "i32x4.les")]
    I32x4LeS,
    /// `d = i32x4.leu(a, b)`.
    #[op(code = 0xc22, fmt = R, ext = V, wasm = 0xfd_003e, asm = "i32x4.leu")]
    I32x4LeU,
    /// `d = i32x4.ges(a, b)`.
    #[op(code = 0xc23, fmt = R, ext = V, wasm = 0xfd_003f, asm = "i32x4.ges")]
    I32x4GeS,
    /// `d = i32x4.geu(a, b)`.
    #[op(code = 0xc24, fmt = R, ext = V, wasm = 0xfd_0040, asm = "i32x4.geu")]
    I32x4GeU,
    /// `d = f32x4.eq(a, b)`.
    #[op(code = 0xc25, fmt = R, ext = V, wasm = 0xfd_0041, asm = "f32x4.eq")]
    F32x4Eq,
    /// `d = f32x4.ne(a, b)`.
    #[op(code = 0xc26, fmt = R, ext = V, wasm = 0xfd_0042, asm = "f32x4.ne")]
    F32x4Ne,
    /// `d = f32x4.lt(a, b)`.
    #[op(code = 0xc27, fmt = R, ext = V, wasm = 0xfd_0043, asm = "f32x4.lt")]
    F32x4Lt,
    /// `d = f32x4.gt(a, b)`.
    #[op(code = 0xc28, fmt = R, ext = V, wasm = 0xfd_0044, asm = "f32x4.gt")]
    F32x4Gt,
    /// `d = f32x4.le(a, b)`.
    #[op(code = 0xc29, fmt = R, ext = V, wasm = 0xfd_0045, asm = "f32x4.le")]
    F32x4Le,
    /// `d = f32x4.ge(a, b)`.
    #[op(code = 0xc2a, fmt = R, ext = V, wasm = 0xfd_0046, asm = "f32x4.ge")]
    F32x4Ge,
    /// `d = f64x2.eq(a, b)`.
    #[op(code = 0xc2b, fmt = R, ext = V, wasm = 0xfd_0047, asm = "f64x2.eq")]
    F64x2Eq,
    /// `d = f64x2.ne(a, b)`.
    #[op(code = 0xc2c, fmt = R, ext = V, wasm = 0xfd_0048, asm = "f64x2.ne")]
    F64x2Ne,
    /// `d = f64x2.lt(a, b)`.
    #[op(code = 0xc2d, fmt = R, ext = V, wasm = 0xfd_0049, asm = "f64x2.lt")]
    F64x2Lt,
    /// `d = f64x2.gt(a, b)`.
    #[op(code = 0xc2e, fmt = R, ext = V, wasm = 0xfd_004a, asm = "f64x2.gt")]
    F64x2Gt,
    /// `d = f64x2.le(a, b)`.
    #[op(code = 0xc2f, fmt = R, ext = V, wasm = 0xfd_004b, asm = "f64x2.le")]
    F64x2Le,
    /// `d = f64x2.ge(a, b)`.
    #[op(code = 0xc30, fmt = R, ext = V, wasm = 0xfd_004c, asm = "f64x2.ge")]
    F64x2Ge,
    /// `d = s128.not(a)`.
    #[op(code = 0xc31, fmt = R, ext = V, wasm = 0xfd_004d, asm = "s128.not", args = [reg, reg, none])]
    S128Not,
    /// `d = s128.and(a, b)`.
    #[op(code = 0xc32, fmt = R, ext = V, wasm = 0xfd_004e, asm = "s128.and")]
    S128And,
    /// `d = s128.andnot(a, b)`.
    #[op(code = 0xc33, fmt = R, ext = V, wasm = 0xfd_004f, asm = "s128.andnot")]
    S128AndNot,
    /// `d = s128.or(a, b)`.
    #[op(code = 0xc34, fmt = R, ext = V, wasm = 0xfd_0050, asm = "s128.or")]
    S128Or,
    /// `d = s128.xor(a, b)`.
    #[op(code = 0xc35, fmt = R, ext = V, wasm = 0xfd_0051, asm = "s128.xor")]
    S128Xor,
    /// `d = s128.select(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xc36, fmt = R, ext = V, wasm = 0xfd_0052, asm = "s128.select")]
    S128Select,
    /// `d = v128.anytrue(a)`.
    #[op(code = 0xc37, fmt = R, ext = V, wasm = 0xfd_0053, asm = "v128.anytrue", args = [reg, reg, none])]
    V128AnyTrue,
    /// `d = f32x4.demotef64x2zero(a)`.
    #[op(code = 0xc38, fmt = R, ext = V, wasm = 0xfd_005e, asm = "f32x4.demotef64x2zero", args = [reg, reg, none])]
    F32x4DemoteF64x2Zero,
    /// `d = f64x2.promotelowf32x4(a)`.
    #[op(code = 0xc39, fmt = R, ext = V, wasm = 0xfd_005f, asm = "f64x2.promotelowf32x4", args = [reg, reg, none])]
    F64x2PromoteLowF32x4,
    /// `d = i8x16.abs(a)`.
    #[op(code = 0xc3a, fmt = R, ext = V, wasm = 0xfd_0060, asm = "i8x16.abs", args = [reg, reg, none])]
    I8x16Abs,
    /// `d = i8x16.neg(a)`.
    #[op(code = 0xc3b, fmt = R, ext = V, wasm = 0xfd_0061, asm = "i8x16.neg", args = [reg, reg, none])]
    I8x16Neg,
    /// `d = i8x16.popcnt(a)`.
    #[op(code = 0xc3c, fmt = R, ext = V, wasm = 0xfd_0062, asm = "i8x16.popcnt", args = [reg, reg, none])]
    I8x16Popcnt,
    /// `d = i8x16.alltrue(a)`.
    #[op(code = 0xc3d, fmt = R, ext = V, wasm = 0xfd_0063, asm = "i8x16.alltrue", args = [reg, reg, none])]
    I8x16AllTrue,
    /// `d = i8x16.bitmask(a)`.
    #[op(code = 0xc3e, fmt = R, ext = V, wasm = 0xfd_0064, asm = "i8x16.bitmask", args = [reg, reg, none])]
    I8x16BitMask,
    /// `d = i8x16.sconverti16x8(a, b)`.
    #[op(code = 0xc3f, fmt = R, ext = V, wasm = 0xfd_0065, asm = "i8x16.sconverti16x8")]
    I8x16SConvertI16x8,
    /// `d = i8x16.uconverti16x8(a, b)`.
    #[op(code = 0xc40, fmt = R, ext = V, wasm = 0xfd_0066, asm = "i8x16.uconverti16x8")]
    I8x16UConvertI16x8,
    /// `d = f32x4.ceil(a)`.
    #[op(code = 0xc41, fmt = R, ext = V, wasm = 0xfd_0067, asm = "f32x4.ceil", args = [reg, reg, none])]
    F32x4Ceil,
    /// `d = f32x4.floor(a)`.
    #[op(code = 0xc42, fmt = R, ext = V, wasm = 0xfd_0068, asm = "f32x4.floor", args = [reg, reg, none])]
    F32x4Floor,
    /// `d = f32x4.trunc(a)`.
    #[op(code = 0xc43, fmt = R, ext = V, wasm = 0xfd_0069, asm = "f32x4.trunc", args = [reg, reg, none])]
    F32x4Trunc,
    /// `d = f32x4.nearestint(a)`.
    #[op(code = 0xc44, fmt = R, ext = V, wasm = 0xfd_006a, asm = "f32x4.nearestint", args = [reg, reg, none])]
    F32x4NearestInt,
    /// `d = i8x16.shl(a, b)`.
    #[op(code = 0xc45, fmt = R, ext = V, wasm = 0xfd_006b, asm = "i8x16.shl")]
    I8x16Shl,
    /// `d = i8x16.shrs(a, b)`.
    #[op(code = 0xc46, fmt = R, ext = V, wasm = 0xfd_006c, asm = "i8x16.shrs")]
    I8x16ShrS,
    /// `d = i8x16.shru(a, b)`.
    #[op(code = 0xc47, fmt = R, ext = V, wasm = 0xfd_006d, asm = "i8x16.shru")]
    I8x16ShrU,
    /// `d = i8x16.add(a, b)`.
    #[op(code = 0xc48, fmt = R, ext = V, wasm = 0xfd_006e, asm = "i8x16.add")]
    I8x16Add,
    /// `d = i8x16.addsats(a, b)`.
    #[op(code = 0xc49, fmt = R, ext = V, wasm = 0xfd_006f, asm = "i8x16.addsats")]
    I8x16AddSatS,
    /// `d = i8x16.addsatu(a, b)`.
    #[op(code = 0xc4a, fmt = R, ext = V, wasm = 0xfd_0070, asm = "i8x16.addsatu")]
    I8x16AddSatU,
    /// `d = i8x16.sub(a, b)`.
    #[op(code = 0xc4b, fmt = R, ext = V, wasm = 0xfd_0071, asm = "i8x16.sub")]
    I8x16Sub,
    /// `d = i8x16.subsats(a, b)`.
    #[op(code = 0xc4c, fmt = R, ext = V, wasm = 0xfd_0072, asm = "i8x16.subsats")]
    I8x16SubSatS,
    /// `d = i8x16.subsatu(a, b)`.
    #[op(code = 0xc4d, fmt = R, ext = V, wasm = 0xfd_0073, asm = "i8x16.subsatu")]
    I8x16SubSatU,
    /// `d = f64x2.ceil(a)`.
    #[op(code = 0xc4e, fmt = R, ext = V, wasm = 0xfd_0074, asm = "f64x2.ceil", args = [reg, reg, none])]
    F64x2Ceil,
    /// `d = f64x2.floor(a)`.
    #[op(code = 0xc4f, fmt = R, ext = V, wasm = 0xfd_0075, asm = "f64x2.floor", args = [reg, reg, none])]
    F64x2Floor,
    /// `d = i8x16.mins(a, b)`.
    #[op(code = 0xc50, fmt = R, ext = V, wasm = 0xfd_0076, asm = "i8x16.mins")]
    I8x16MinS,
    /// `d = i8x16.minu(a, b)`.
    #[op(code = 0xc51, fmt = R, ext = V, wasm = 0xfd_0077, asm = "i8x16.minu")]
    I8x16MinU,
    /// `d = i8x16.maxs(a, b)`.
    #[op(code = 0xc52, fmt = R, ext = V, wasm = 0xfd_0078, asm = "i8x16.maxs")]
    I8x16MaxS,
    /// `d = i8x16.maxu(a, b)`.
    #[op(code = 0xc53, fmt = R, ext = V, wasm = 0xfd_0079, asm = "i8x16.maxu")]
    I8x16MaxU,
    /// `d = f64x2.trunc(a)`.
    #[op(code = 0xc54, fmt = R, ext = V, wasm = 0xfd_007a, asm = "f64x2.trunc", args = [reg, reg, none])]
    F64x2Trunc,
    /// `d = i8x16.roundingaverageu(a, b)`.
    #[op(code = 0xc55, fmt = R, ext = V, wasm = 0xfd_007b, asm = "i8x16.roundingaverageu")]
    I8x16RoundingAverageU,
    /// `d = i16x8.extaddpairwisei8x16s(a)`.
    #[op(code = 0xc56, fmt = R, ext = V, wasm = 0xfd_007c, asm = "i16x8.extaddpairwisei8x16s", args = [reg, reg, none])]
    I16x8ExtAddPairwiseI8x16S,
    /// `d = i16x8.extaddpairwisei8x16u(a)`.
    #[op(code = 0xc57, fmt = R, ext = V, wasm = 0xfd_007d, asm = "i16x8.extaddpairwisei8x16u", args = [reg, reg, none])]
    I16x8ExtAddPairwiseI8x16U,
    /// `d = i32x4.extaddpairwisei16x8s(a)`.
    #[op(code = 0xc58, fmt = R, ext = V, wasm = 0xfd_007e, asm = "i32x4.extaddpairwisei16x8s", args = [reg, reg, none])]
    I32x4ExtAddPairwiseI16x8S,
    /// `d = i32x4.extaddpairwisei16x8u(a)`.
    #[op(code = 0xc59, fmt = R, ext = V, wasm = 0xfd_007f, asm = "i32x4.extaddpairwisei16x8u", args = [reg, reg, none])]
    I32x4ExtAddPairwiseI16x8U,
    /// `d = i16x8.abs(a)`.
    #[op(code = 0xc5a, fmt = R, ext = V, wasm = 0xfd_0080, asm = "i16x8.abs", args = [reg, reg, none])]
    I16x8Abs,
    /// `d = i16x8.neg(a)`.
    #[op(code = 0xc5b, fmt = R, ext = V, wasm = 0xfd_0081, asm = "i16x8.neg", args = [reg, reg, none])]
    I16x8Neg,
    /// `d = i16x8.q15mulrsats(a, b)`.
    #[op(code = 0xc5c, fmt = R, ext = V, wasm = 0xfd_0082, asm = "i16x8.q15mulrsats")]
    I16x8Q15MulRSatS,
    /// `d = i16x8.alltrue(a)`.
    #[op(code = 0xc5d, fmt = R, ext = V, wasm = 0xfd_0083, asm = "i16x8.alltrue", args = [reg, reg, none])]
    I16x8AllTrue,
    /// `d = i16x8.bitmask(a)`.
    #[op(code = 0xc5e, fmt = R, ext = V, wasm = 0xfd_0084, asm = "i16x8.bitmask", args = [reg, reg, none])]
    I16x8BitMask,
    /// `d = i16x8.sconverti32x4(a, b)`.
    #[op(code = 0xc5f, fmt = R, ext = V, wasm = 0xfd_0085, asm = "i16x8.sconverti32x4")]
    I16x8SConvertI32x4,
    /// `d = i16x8.uconverti32x4(a, b)`.
    #[op(code = 0xc60, fmt = R, ext = V, wasm = 0xfd_0086, asm = "i16x8.uconverti32x4")]
    I16x8UConvertI32x4,
    /// `d = i16x8.sconverti8x16low(a)`.
    #[op(code = 0xc61, fmt = R, ext = V, wasm = 0xfd_0087, asm = "i16x8.sconverti8x16low", args = [reg, reg, none])]
    I16x8SConvertI8x16Low,
    /// `d = i16x8.sconverti8x16high(a)`.
    #[op(code = 0xc62, fmt = R, ext = V, wasm = 0xfd_0088, asm = "i16x8.sconverti8x16high", args = [reg, reg, none])]
    I16x8SConvertI8x16High,
    /// `d = i16x8.uconverti8x16low(a)`.
    #[op(code = 0xc63, fmt = R, ext = V, wasm = 0xfd_0089, asm = "i16x8.uconverti8x16low", args = [reg, reg, none])]
    I16x8UConvertI8x16Low,
    /// `d = i16x8.uconverti8x16high(a)`.
    #[op(code = 0xc64, fmt = R, ext = V, wasm = 0xfd_008a, asm = "i16x8.uconverti8x16high", args = [reg, reg, none])]
    I16x8UConvertI8x16High,
    /// `d = i16x8.shl(a, b)`.
    #[op(code = 0xc65, fmt = R, ext = V, wasm = 0xfd_008b, asm = "i16x8.shl")]
    I16x8Shl,
    /// `d = i16x8.shrs(a, b)`.
    #[op(code = 0xc66, fmt = R, ext = V, wasm = 0xfd_008c, asm = "i16x8.shrs")]
    I16x8ShrS,
    /// `d = i16x8.shru(a, b)`.
    #[op(code = 0xc67, fmt = R, ext = V, wasm = 0xfd_008d, asm = "i16x8.shru")]
    I16x8ShrU,
    /// `d = i16x8.add(a, b)`.
    #[op(code = 0xc68, fmt = R, ext = V, wasm = 0xfd_008e, asm = "i16x8.add")]
    I16x8Add,
    /// `d = i16x8.addsats(a, b)`.
    #[op(code = 0xc69, fmt = R, ext = V, wasm = 0xfd_008f, asm = "i16x8.addsats")]
    I16x8AddSatS,
    /// `d = i16x8.addsatu(a, b)`.
    #[op(code = 0xc6a, fmt = R, ext = V, wasm = 0xfd_0090, asm = "i16x8.addsatu")]
    I16x8AddSatU,
    /// `d = i16x8.sub(a, b)`.
    #[op(code = 0xc6b, fmt = R, ext = V, wasm = 0xfd_0091, asm = "i16x8.sub")]
    I16x8Sub,
    /// `d = i16x8.subsats(a, b)`.
    #[op(code = 0xc6c, fmt = R, ext = V, wasm = 0xfd_0092, asm = "i16x8.subsats")]
    I16x8SubSatS,
    /// `d = i16x8.subsatu(a, b)`.
    #[op(code = 0xc6d, fmt = R, ext = V, wasm = 0xfd_0093, asm = "i16x8.subsatu")]
    I16x8SubSatU,
    /// `d = f64x2.nearestint(a)`.
    #[op(code = 0xc6e, fmt = R, ext = V, wasm = 0xfd_0094, asm = "f64x2.nearestint", args = [reg, reg, none])]
    F64x2NearestInt,
    /// `d = i16x8.mul(a, b)`.
    #[op(code = 0xc6f, fmt = R, ext = V, wasm = 0xfd_0095, asm = "i16x8.mul")]
    I16x8Mul,
    /// `d = i16x8.mins(a, b)`.
    #[op(code = 0xc70, fmt = R, ext = V, wasm = 0xfd_0096, asm = "i16x8.mins")]
    I16x8MinS,
    /// `d = i16x8.minu(a, b)`.
    #[op(code = 0xc71, fmt = R, ext = V, wasm = 0xfd_0097, asm = "i16x8.minu")]
    I16x8MinU,
    /// `d = i16x8.maxs(a, b)`.
    #[op(code = 0xc72, fmt = R, ext = V, wasm = 0xfd_0098, asm = "i16x8.maxs")]
    I16x8MaxS,
    /// `d = i16x8.maxu(a, b)`.
    #[op(code = 0xc73, fmt = R, ext = V, wasm = 0xfd_0099, asm = "i16x8.maxu")]
    I16x8MaxU,
    /// `d = i16x8.roundingaverageu(a, b)`.
    #[op(code = 0xc74, fmt = R, ext = V, wasm = 0xfd_009b, asm = "i16x8.roundingaverageu")]
    I16x8RoundingAverageU,
    /// `d = i16x8.extmullowi8x16s(a, b)`.
    #[op(code = 0xc75, fmt = R, ext = V, wasm = 0xfd_009c, asm = "i16x8.extmullowi8x16s")]
    I16x8ExtMulLowI8x16S,
    /// `d = i16x8.extmulhighi8x16s(a, b)`.
    #[op(code = 0xc76, fmt = R, ext = V, wasm = 0xfd_009d, asm = "i16x8.extmulhighi8x16s")]
    I16x8ExtMulHighI8x16S,
    /// `d = i16x8.extmullowi8x16u(a, b)`.
    #[op(code = 0xc77, fmt = R, ext = V, wasm = 0xfd_009e, asm = "i16x8.extmullowi8x16u")]
    I16x8ExtMulLowI8x16U,
    /// `d = i16x8.extmulhighi8x16u(a, b)`.
    #[op(code = 0xc78, fmt = R, ext = V, wasm = 0xfd_009f, asm = "i16x8.extmulhighi8x16u")]
    I16x8ExtMulHighI8x16U,
    /// `d = i32x4.abs(a)`.
    #[op(code = 0xc79, fmt = R, ext = V, wasm = 0xfd_00a0, asm = "i32x4.abs", args = [reg, reg, none])]
    I32x4Abs,
    /// `d = i32x4.neg(a)`.
    #[op(code = 0xc7a, fmt = R, ext = V, wasm = 0xfd_00a1, asm = "i32x4.neg", args = [reg, reg, none])]
    I32x4Neg,
    /// `d = i32x4.alltrue(a)`.
    #[op(code = 0xc7b, fmt = R, ext = V, wasm = 0xfd_00a3, asm = "i32x4.alltrue", args = [reg, reg, none])]
    I32x4AllTrue,
    /// `d = i32x4.bitmask(a)`.
    #[op(code = 0xc7c, fmt = R, ext = V, wasm = 0xfd_00a4, asm = "i32x4.bitmask", args = [reg, reg, none])]
    I32x4BitMask,
    /// `d = i32x4.sconverti16x8low(a)`.
    #[op(code = 0xc7d, fmt = R, ext = V, wasm = 0xfd_00a7, asm = "i32x4.sconverti16x8low", args = [reg, reg, none])]
    I32x4SConvertI16x8Low,
    /// `d = i32x4.sconverti16x8high(a)`.
    #[op(code = 0xc7e, fmt = R, ext = V, wasm = 0xfd_00a8, asm = "i32x4.sconverti16x8high", args = [reg, reg, none])]
    I32x4SConvertI16x8High,
    /// `d = i32x4.uconverti16x8low(a)`.
    #[op(code = 0xc7f, fmt = R, ext = V, wasm = 0xfd_00a9, asm = "i32x4.uconverti16x8low", args = [reg, reg, none])]
    I32x4UConvertI16x8Low,
    /// `d = i32x4.uconverti16x8high(a)`.
    #[op(code = 0xc80, fmt = R, ext = V, wasm = 0xfd_00aa, asm = "i32x4.uconverti16x8high", args = [reg, reg, none])]
    I32x4UConvertI16x8High,
    /// `d = i32x4.shl(a, b)`.
    #[op(code = 0xc81, fmt = R, ext = V, wasm = 0xfd_00ab, asm = "i32x4.shl")]
    I32x4Shl,
    /// `d = i32x4.shrs(a, b)`.
    #[op(code = 0xc82, fmt = R, ext = V, wasm = 0xfd_00ac, asm = "i32x4.shrs")]
    I32x4ShrS,
    /// `d = i32x4.shru(a, b)`.
    #[op(code = 0xc83, fmt = R, ext = V, wasm = 0xfd_00ad, asm = "i32x4.shru")]
    I32x4ShrU,
    /// `d = i32x4.add(a, b)`.
    #[op(code = 0xc84, fmt = R, ext = V, wasm = 0xfd_00ae, asm = "i32x4.add")]
    I32x4Add,
    /// `d = i32x4.sub(a, b)`.
    #[op(code = 0xc85, fmt = R, ext = V, wasm = 0xfd_00b1, asm = "i32x4.sub")]
    I32x4Sub,
    /// `d = i32x4.mul(a, b)`.
    #[op(code = 0xc86, fmt = R, ext = V, wasm = 0xfd_00b5, asm = "i32x4.mul")]
    I32x4Mul,
    /// `d = i32x4.mins(a, b)`.
    #[op(code = 0xc87, fmt = R, ext = V, wasm = 0xfd_00b6, asm = "i32x4.mins")]
    I32x4MinS,
    /// `d = i32x4.minu(a, b)`.
    #[op(code = 0xc88, fmt = R, ext = V, wasm = 0xfd_00b7, asm = "i32x4.minu")]
    I32x4MinU,
    /// `d = i32x4.maxs(a, b)`.
    #[op(code = 0xc89, fmt = R, ext = V, wasm = 0xfd_00b8, asm = "i32x4.maxs")]
    I32x4MaxS,
    /// `d = i32x4.maxu(a, b)`.
    #[op(code = 0xc8a, fmt = R, ext = V, wasm = 0xfd_00b9, asm = "i32x4.maxu")]
    I32x4MaxU,
    /// `d = i32x4.doti16x8s(a, b)`.
    #[op(code = 0xc8b, fmt = R, ext = V, wasm = 0xfd_00ba, asm = "i32x4.doti16x8s")]
    I32x4DotI16x8S,
    /// `d = i32x4.extmullowi16x8s(a, b)`.
    #[op(code = 0xc8c, fmt = R, ext = V, wasm = 0xfd_00bc, asm = "i32x4.extmullowi16x8s")]
    I32x4ExtMulLowI16x8S,
    /// `d = i32x4.extmulhighi16x8s(a, b)`.
    #[op(code = 0xc8d, fmt = R, ext = V, wasm = 0xfd_00bd, asm = "i32x4.extmulhighi16x8s")]
    I32x4ExtMulHighI16x8S,
    /// `d = i32x4.extmullowi16x8u(a, b)`.
    #[op(code = 0xc8e, fmt = R, ext = V, wasm = 0xfd_00be, asm = "i32x4.extmullowi16x8u")]
    I32x4ExtMulLowI16x8U,
    /// `d = i32x4.extmulhighi16x8u(a, b)`.
    #[op(code = 0xc8f, fmt = R, ext = V, wasm = 0xfd_00bf, asm = "i32x4.extmulhighi16x8u")]
    I32x4ExtMulHighI16x8U,
    /// `d = i64x2.abs(a)`.
    #[op(code = 0xc90, fmt = R, ext = V, wasm = 0xfd_00c0, asm = "i64x2.abs", args = [reg, reg, none])]
    I64x2Abs,
    /// `d = i64x2.neg(a)`.
    #[op(code = 0xc91, fmt = R, ext = V, wasm = 0xfd_00c1, asm = "i64x2.neg", args = [reg, reg, none])]
    I64x2Neg,
    /// `d = i64x2.alltrue(a)`.
    #[op(code = 0xc92, fmt = R, ext = V, wasm = 0xfd_00c3, asm = "i64x2.alltrue", args = [reg, reg, none])]
    I64x2AllTrue,
    /// `d = i64x2.bitmask(a)`.
    #[op(code = 0xc93, fmt = R, ext = V, wasm = 0xfd_00c4, asm = "i64x2.bitmask", args = [reg, reg, none])]
    I64x2BitMask,
    /// `d = i64x2.sconverti32x4low(a)`.
    #[op(code = 0xc94, fmt = R, ext = V, wasm = 0xfd_00c7, asm = "i64x2.sconverti32x4low", args = [reg, reg, none])]
    I64x2SConvertI32x4Low,
    /// `d = i64x2.sconverti32x4high(a)`.
    #[op(code = 0xc95, fmt = R, ext = V, wasm = 0xfd_00c8, asm = "i64x2.sconverti32x4high", args = [reg, reg, none])]
    I64x2SConvertI32x4High,
    /// `d = i64x2.uconverti32x4low(a)`.
    #[op(code = 0xc96, fmt = R, ext = V, wasm = 0xfd_00c9, asm = "i64x2.uconverti32x4low", args = [reg, reg, none])]
    I64x2UConvertI32x4Low,
    /// `d = i64x2.uconverti32x4high(a)`.
    #[op(code = 0xc97, fmt = R, ext = V, wasm = 0xfd_00ca, asm = "i64x2.uconverti32x4high", args = [reg, reg, none])]
    I64x2UConvertI32x4High,
    /// `d = i64x2.shl(a, b)`.
    #[op(code = 0xc98, fmt = R, ext = V, wasm = 0xfd_00cb, asm = "i64x2.shl")]
    I64x2Shl,
    /// `d = i64x2.shrs(a, b)`.
    #[op(code = 0xc99, fmt = R, ext = V, wasm = 0xfd_00cc, asm = "i64x2.shrs")]
    I64x2ShrS,
    /// `d = i64x2.shru(a, b)`.
    #[op(code = 0xc9a, fmt = R, ext = V, wasm = 0xfd_00cd, asm = "i64x2.shru")]
    I64x2ShrU,
    /// `d = i64x2.add(a, b)`.
    #[op(code = 0xc9b, fmt = R, ext = V, wasm = 0xfd_00ce, asm = "i64x2.add")]
    I64x2Add,
    /// `d = i64x2.sub(a, b)`.
    #[op(code = 0xc9c, fmt = R, ext = V, wasm = 0xfd_00d1, asm = "i64x2.sub")]
    I64x2Sub,
    /// `d = i64x2.mul(a, b)`.
    #[op(code = 0xc9d, fmt = R, ext = V, wasm = 0xfd_00d5, asm = "i64x2.mul")]
    I64x2Mul,
    /// `d = i64x2.eq(a, b)`.
    #[op(code = 0xc9e, fmt = R, ext = V, wasm = 0xfd_00d6, asm = "i64x2.eq")]
    I64x2Eq,
    /// `d = i64x2.ne(a, b)`.
    #[op(code = 0xc9f, fmt = R, ext = V, wasm = 0xfd_00d7, asm = "i64x2.ne")]
    I64x2Ne,
    /// `d = i64x2.lts(a, b)`.
    #[op(code = 0xca0, fmt = R, ext = V, wasm = 0xfd_00d8, asm = "i64x2.lts")]
    I64x2LtS,
    /// `d = i64x2.gts(a, b)`.
    #[op(code = 0xca1, fmt = R, ext = V, wasm = 0xfd_00d9, asm = "i64x2.gts")]
    I64x2GtS,
    /// `d = i64x2.les(a, b)`.
    #[op(code = 0xca2, fmt = R, ext = V, wasm = 0xfd_00da, asm = "i64x2.les")]
    I64x2LeS,
    /// `d = i64x2.ges(a, b)`.
    #[op(code = 0xca3, fmt = R, ext = V, wasm = 0xfd_00db, asm = "i64x2.ges")]
    I64x2GeS,
    /// `d = i64x2.extmullowi32x4s(a, b)`.
    #[op(code = 0xca4, fmt = R, ext = V, wasm = 0xfd_00dc, asm = "i64x2.extmullowi32x4s")]
    I64x2ExtMulLowI32x4S,
    /// `d = i64x2.extmulhighi32x4s(a, b)`.
    #[op(code = 0xca5, fmt = R, ext = V, wasm = 0xfd_00dd, asm = "i64x2.extmulhighi32x4s")]
    I64x2ExtMulHighI32x4S,
    /// `d = i64x2.extmullowi32x4u(a, b)`.
    #[op(code = 0xca6, fmt = R, ext = V, wasm = 0xfd_00de, asm = "i64x2.extmullowi32x4u")]
    I64x2ExtMulLowI32x4U,
    /// `d = i64x2.extmulhighi32x4u(a, b)`.
    #[op(code = 0xca7, fmt = R, ext = V, wasm = 0xfd_00df, asm = "i64x2.extmulhighi32x4u")]
    I64x2ExtMulHighI32x4U,
    /// `d = f32x4.abs(a)`.
    #[op(code = 0xca8, fmt = R, ext = V, wasm = 0xfd_00e0, asm = "f32x4.abs", args = [reg, reg, none])]
    F32x4Abs,
    /// `d = f32x4.neg(a)`.
    #[op(code = 0xca9, fmt = R, ext = V, wasm = 0xfd_00e1, asm = "f32x4.neg", args = [reg, reg, none])]
    F32x4Neg,
    /// `d = f32x4.sqrt(a)`.
    #[op(code = 0xcaa, fmt = R, ext = V, wasm = 0xfd_00e3, asm = "f32x4.sqrt", args = [reg, reg, none])]
    F32x4Sqrt,
    /// `d = f32x4.add(a, b)`.
    #[op(code = 0xcab, fmt = R, ext = V, wasm = 0xfd_00e4, asm = "f32x4.add")]
    F32x4Add,
    /// `d = f32x4.sub(a, b)`.
    #[op(code = 0xcac, fmt = R, ext = V, wasm = 0xfd_00e5, asm = "f32x4.sub")]
    F32x4Sub,
    /// `d = f32x4.mul(a, b)`.
    #[op(code = 0xcad, fmt = R, ext = V, wasm = 0xfd_00e6, asm = "f32x4.mul")]
    F32x4Mul,
    /// `d = f32x4.div(a, b)`.
    #[op(code = 0xcae, fmt = R, ext = V, wasm = 0xfd_00e7, asm = "f32x4.div")]
    F32x4Div,
    /// `d = f32x4.min(a, b)`.
    #[op(code = 0xcaf, fmt = R, ext = V, wasm = 0xfd_00e8, asm = "f32x4.min")]
    F32x4Min,
    /// `d = f32x4.max(a, b)`.
    #[op(code = 0xcb0, fmt = R, ext = V, wasm = 0xfd_00e9, asm = "f32x4.max")]
    F32x4Max,
    /// `d = f32x4.pmin(a, b)`.
    #[op(code = 0xcb1, fmt = R, ext = V, wasm = 0xfd_00ea, asm = "f32x4.pmin")]
    F32x4Pmin,
    /// `d = f32x4.pmax(a, b)`.
    #[op(code = 0xcb2, fmt = R, ext = V, wasm = 0xfd_00eb, asm = "f32x4.pmax")]
    F32x4Pmax,
    /// `d = f64x2.abs(a)`.
    #[op(code = 0xcb3, fmt = R, ext = V, wasm = 0xfd_00ec, asm = "f64x2.abs", args = [reg, reg, none])]
    F64x2Abs,
    /// `d = f64x2.neg(a)`.
    #[op(code = 0xcb4, fmt = R, ext = V, wasm = 0xfd_00ed, asm = "f64x2.neg", args = [reg, reg, none])]
    F64x2Neg,
    /// `d = f64x2.sqrt(a)`.
    #[op(code = 0xcb5, fmt = R, ext = V, wasm = 0xfd_00ef, asm = "f64x2.sqrt", args = [reg, reg, none])]
    F64x2Sqrt,
    /// `d = f64x2.add(a, b)`.
    #[op(code = 0xcb6, fmt = R, ext = V, wasm = 0xfd_00f0, asm = "f64x2.add")]
    F64x2Add,
    /// `d = f64x2.sub(a, b)`.
    #[op(code = 0xcb7, fmt = R, ext = V, wasm = 0xfd_00f1, asm = "f64x2.sub")]
    F64x2Sub,
    /// `d = f64x2.mul(a, b)`.
    #[op(code = 0xcb8, fmt = R, ext = V, wasm = 0xfd_00f2, asm = "f64x2.mul")]
    F64x2Mul,
    /// `d = f64x2.div(a, b)`.
    #[op(code = 0xcb9, fmt = R, ext = V, wasm = 0xfd_00f3, asm = "f64x2.div")]
    F64x2Div,
    /// `d = f64x2.min(a, b)`.
    #[op(code = 0xcba, fmt = R, ext = V, wasm = 0xfd_00f4, asm = "f64x2.min")]
    F64x2Min,
    /// `d = f64x2.max(a, b)`.
    #[op(code = 0xcbb, fmt = R, ext = V, wasm = 0xfd_00f5, asm = "f64x2.max")]
    F64x2Max,
    /// `d = f64x2.pmin(a, b)`.
    #[op(code = 0xcbc, fmt = R, ext = V, wasm = 0xfd_00f6, asm = "f64x2.pmin")]
    F64x2Pmin,
    /// `d = f64x2.pmax(a, b)`.
    #[op(code = 0xcbd, fmt = R, ext = V, wasm = 0xfd_00f7, asm = "f64x2.pmax")]
    F64x2Pmax,
    /// `d = i32x4.sconvertf32x4(a)`.
    #[op(code = 0xcbe, fmt = R, ext = V, wasm = 0xfd_00f8, asm = "i32x4.sconvertf32x4", args = [reg, reg, none])]
    I32x4SConvertF32x4,
    /// `d = i32x4.uconvertf32x4(a)`.
    #[op(code = 0xcbf, fmt = R, ext = V, wasm = 0xfd_00f9, asm = "i32x4.uconvertf32x4", args = [reg, reg, none])]
    I32x4UConvertF32x4,
    /// `d = f32x4.sconverti32x4(a)`.
    #[op(code = 0xcc0, fmt = R, ext = V, wasm = 0xfd_00fa, asm = "f32x4.sconverti32x4", args = [reg, reg, none])]
    F32x4SConvertI32x4,
    /// `d = f32x4.uconverti32x4(a)`.
    #[op(code = 0xcc1, fmt = R, ext = V, wasm = 0xfd_00fb, asm = "f32x4.uconverti32x4", args = [reg, reg, none])]
    F32x4UConvertI32x4,
    /// `d = i32x4.truncsatf64x2szero(a)`.
    #[op(code = 0xcc2, fmt = R, ext = V, wasm = 0xfd_00fc, asm = "i32x4.truncsatf64x2szero", args = [reg, reg, none])]
    I32x4TruncSatF64x2SZero,
    /// `d = i32x4.truncsatf64x2uzero(a)`.
    #[op(code = 0xcc3, fmt = R, ext = V, wasm = 0xfd_00fd, asm = "i32x4.truncsatf64x2uzero", args = [reg, reg, none])]
    I32x4TruncSatF64x2UZero,
    /// `d = f64x2.convertlowi32x4s(a)`.
    #[op(code = 0xcc4, fmt = R, ext = V, wasm = 0xfd_00fe, asm = "f64x2.convertlowi32x4s", args = [reg, reg, none])]
    F64x2ConvertLowI32x4S,
    /// `d = f64x2.convertlowi32x4u(a)`.
    #[op(code = 0xcc5, fmt = R, ext = V, wasm = 0xfd_00ff, asm = "f64x2.convertlowi32x4u", args = [reg, reg, none])]
    F64x2ConvertLowI32x4U,
    /// `d = i8x16.relaxedswizzle(a, b)`.
    #[op(code = 0xcc6, fmt = R, ext = V, wasm = 0xfd_0100, asm = "i8x16.relaxedswizzle")]
    I8x16RelaxedSwizzle,
    /// `d = i32x4.relaxedtruncf32x4s(a)`.
    #[op(code = 0xcc7, fmt = R, ext = V, wasm = 0xfd_0101, asm = "i32x4.relaxedtruncf32x4s", args = [reg, reg, none])]
    I32x4RelaxedTruncF32x4S,
    /// `d = i32x4.relaxedtruncf32x4u(a)`.
    #[op(code = 0xcc8, fmt = R, ext = V, wasm = 0xfd_0102, asm = "i32x4.relaxedtruncf32x4u", args = [reg, reg, none])]
    I32x4RelaxedTruncF32x4U,
    /// `d = i32x4.relaxedtruncf64x2szero(a)`.
    #[op(code = 0xcc9, fmt = R, ext = V, wasm = 0xfd_0103, asm = "i32x4.relaxedtruncf64x2szero", args = [reg, reg, none])]
    I32x4RelaxedTruncF64x2SZero,
    /// `d = i32x4.relaxedtruncf64x2uzero(a)`.
    #[op(code = 0xcca, fmt = R, ext = V, wasm = 0xfd_0104, asm = "i32x4.relaxedtruncf64x2uzero", args = [reg, reg, none])]
    I32x4RelaxedTruncF64x2UZero,
    /// `d = f32x4.qfma(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xccb, fmt = R, ext = V, wasm = 0xfd_0105, asm = "f32x4.qfma")]
    F32x4Qfma,
    /// `d = f32x4.qfms(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xccc, fmt = R, ext = V, wasm = 0xfd_0106, asm = "f32x4.qfms")]
    F32x4Qfms,
    /// `d = f64x2.qfma(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xccd, fmt = R, ext = V, wasm = 0xfd_0107, asm = "f64x2.qfma")]
    F64x2Qfma,
    /// `d = f64x2.qfms(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xcce, fmt = R, ext = V, wasm = 0xfd_0108, asm = "f64x2.qfms")]
    F64x2Qfms,
    /// `d = i8x16.relaxedlaneselect(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xccf, fmt = R, ext = V, wasm = 0xfd_0109, asm = "i8x16.relaxedlaneselect")]
    I8x16RelaxedLaneSelect,
    /// `d = i16x8.relaxedlaneselect(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xcd0, fmt = R, ext = V, wasm = 0xfd_010a, asm = "i16x8.relaxedlaneselect")]
    I16x8RelaxedLaneSelect,
    /// `d = i32x4.relaxedlaneselect(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xcd1, fmt = R, ext = V, wasm = 0xfd_010b, asm = "i32x4.relaxedlaneselect")]
    I32x4RelaxedLaneSelect,
    /// `d = i64x2.relaxedlaneselect(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xcd2, fmt = R, ext = V, wasm = 0xfd_010c, asm = "i64x2.relaxedlaneselect")]
    I64x2RelaxedLaneSelect,
    /// `d = f32x4.relaxedmin(a, b)`.
    #[op(code = 0xcd3, fmt = R, ext = V, wasm = 0xfd_010d, asm = "f32x4.relaxedmin")]
    F32x4RelaxedMin,
    /// `d = f32x4.relaxedmax(a, b)`.
    #[op(code = 0xcd4, fmt = R, ext = V, wasm = 0xfd_010e, asm = "f32x4.relaxedmax")]
    F32x4RelaxedMax,
    /// `d = f64x2.relaxedmin(a, b)`.
    #[op(code = 0xcd5, fmt = R, ext = V, wasm = 0xfd_010f, asm = "f64x2.relaxedmin")]
    F64x2RelaxedMin,
    /// `d = f64x2.relaxedmax(a, b)`.
    #[op(code = 0xcd6, fmt = R, ext = V, wasm = 0xfd_0110, asm = "f64x2.relaxedmax")]
    F64x2RelaxedMax,
    /// `d = i16x8.relaxedq15mulrs(a, b)`.
    #[op(code = 0xcd7, fmt = R, ext = V, wasm = 0xfd_0111, asm = "i16x8.relaxedq15mulrs")]
    I16x8RelaxedQ15MulRS,
    /// `d = i16x8.doti8x16i7x16s(a, b)`.
    #[op(code = 0xcd8, fmt = R, ext = V, wasm = 0xfd_0112, asm = "i16x8.doti8x16i7x16s")]
    I16x8DotI8x16I7x16S,
    /// `d = i32x4.doti8x16i7x16adds(a, b, d)` (the third operand comes in `d`).
    #[op(code = 0xcd9, fmt = R, ext = V, wasm = 0xfd_0113, asm = "i32x4.doti8x16i7x16adds")]
    I32x4DotI8x16I7x16AddS,
    /// `d = i8x16.extractlanes(a)` of lane `n`.
    #[op(code = 0xcda, fmt = I, ext = V, wasm = 0xfd_0015, asm = "i8x16.extractlanes", args = [reg, reg, count])]
    I8x16ExtractLaneS,
    /// `d = i8x16.extractlaneu(a)` of lane `n`.
    #[op(code = 0xcdb, fmt = I, ext = V, wasm = 0xfd_0016, asm = "i8x16.extractlaneu", args = [reg, reg, count])]
    I8x16ExtractLaneU,
    /// `d = i16x8.extractlanes(a)` of lane `n`.
    #[op(code = 0xcdc, fmt = I, ext = V, wasm = 0xfd_0018, asm = "i16x8.extractlanes", args = [reg, reg, count])]
    I16x8ExtractLaneS,
    /// `d = i16x8.extractlaneu(a)` of lane `n`.
    #[op(code = 0xcdd, fmt = I, ext = V, wasm = 0xfd_0019, asm = "i16x8.extractlaneu", args = [reg, reg, count])]
    I16x8ExtractLaneU,
    /// `d = i32x4.extractlane(a)` of lane `n`.
    #[op(code = 0xcde, fmt = I, ext = V, wasm = 0xfd_001b, asm = "i32x4.extractlane", args = [reg, reg, count])]
    I32x4ExtractLane,
    /// `d = i64x2.extractlane(a)` of lane `n`.
    #[op(code = 0xcdf, fmt = I, ext = V, wasm = 0xfd_001d, asm = "i64x2.extractlane", args = [reg, reg, count])]
    I64x2ExtractLane,
    /// `d = f32x4.extractlane(a)` of lane `n`.
    #[op(code = 0xce0, fmt = I, ext = V, wasm = 0xfd_001f, asm = "f32x4.extractlane", args = [reg, reg, count])]
    F32x4ExtractLane,
    /// `d = f64x2.extractlane(a)` of lane `n`.
    #[op(code = 0xce1, fmt = I, ext = V, wasm = 0xfd_0021, asm = "f64x2.extractlane", args = [reg, reg, count])]
    F64x2ExtractLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce2, fmt = I, ext = V, wasm = 0xfd_0017, asm = "i8x16.replacelane", args = [reg, reg, count])]
    I8x16ReplaceLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce3, fmt = I, ext = V, wasm = 0xfd_001a, asm = "i16x8.replacelane", args = [reg, reg, count])]
    I16x8ReplaceLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce4, fmt = I, ext = V, wasm = 0xfd_001c, asm = "i32x4.replacelane", args = [reg, reg, count])]
    I32x4ReplaceLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce5, fmt = I, ext = V, wasm = 0xfd_001e, asm = "i64x2.replacelane", args = [reg, reg, count])]
    I64x2ReplaceLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce6, fmt = I, ext = V, wasm = 0xfd_0020, asm = "f32x4.replacelane", args = [reg, reg, count])]
    F32x4ReplaceLane,
    /// `d = ` vector `d` with lane `n` replaced by `a`.
    #[op(code = 0xce7, fmt = I, ext = V, wasm = 0xfd_0022, asm = "f64x2.replacelane", args = [reg, reg, count])]
    F64x2ReplaceLane,
    /// `d = ` shuffle of `a` and `d` by the lane indices `#k`.
    #[op(code = 0xce8, fmt = I, ext = V, wasm = 0xfd_000d, asm = "i8x16.shuffle", args = [reg, reg, pool])]
    I8x16Shuffle,
    /// `d = s128.loadmem [a + n]` (memory 0).
    #[op(code = 0xce9, fmt = I, ext = V, wasm = 0xfd_0000, asm = "s128.loadmem", args = [reg, reg, count])]
    S128LoadMem,
    /// `d = s128.load8x8s [a + n]` (memory 0).
    #[op(code = 0xcea, fmt = I, ext = V, wasm = 0xfd_0001, asm = "s128.load8x8s", args = [reg, reg, count])]
    S128Load8x8S,
    /// `d = s128.load8x8u [a + n]` (memory 0).
    #[op(code = 0xceb, fmt = I, ext = V, wasm = 0xfd_0002, asm = "s128.load8x8u", args = [reg, reg, count])]
    S128Load8x8U,
    /// `d = s128.load16x4s [a + n]` (memory 0).
    #[op(code = 0xcec, fmt = I, ext = V, wasm = 0xfd_0003, asm = "s128.load16x4s", args = [reg, reg, count])]
    S128Load16x4S,
    /// `d = s128.load16x4u [a + n]` (memory 0).
    #[op(code = 0xced, fmt = I, ext = V, wasm = 0xfd_0004, asm = "s128.load16x4u", args = [reg, reg, count])]
    S128Load16x4U,
    /// `d = s128.load32x2s [a + n]` (memory 0).
    #[op(code = 0xcee, fmt = I, ext = V, wasm = 0xfd_0005, asm = "s128.load32x2s", args = [reg, reg, count])]
    S128Load32x2S,
    /// `d = s128.load32x2u [a + n]` (memory 0).
    #[op(code = 0xcef, fmt = I, ext = V, wasm = 0xfd_0006, asm = "s128.load32x2u", args = [reg, reg, count])]
    S128Load32x2U,
    /// `d = s128.load8splat [a + n]` (memory 0).
    #[op(code = 0xcf0, fmt = I, ext = V, wasm = 0xfd_0007, asm = "s128.load8splat", args = [reg, reg, count])]
    S128Load8Splat,
    /// `d = s128.load16splat [a + n]` (memory 0).
    #[op(code = 0xcf1, fmt = I, ext = V, wasm = 0xfd_0008, asm = "s128.load16splat", args = [reg, reg, count])]
    S128Load16Splat,
    /// `d = s128.load32splat [a + n]` (memory 0).
    #[op(code = 0xcf2, fmt = I, ext = V, wasm = 0xfd_0009, asm = "s128.load32splat", args = [reg, reg, count])]
    S128Load32Splat,
    /// `d = s128.load64splat [a + n]` (memory 0).
    #[op(code = 0xcf3, fmt = I, ext = V, wasm = 0xfd_000a, asm = "s128.load64splat", args = [reg, reg, count])]
    S128Load64Splat,
    /// `s128.storemem [a + n] = d` (memory 0).
    #[op(code = 0xcf4, fmt = I, ext = V, wasm = 0xfd_000b, asm = "s128.storemem", args = [reg, reg, count])]
    S128StoreMem,
    /// `d = s128.load32zero [a + n]` (memory 0).
    #[op(code = 0xcf5, fmt = I, ext = V, wasm = 0xfd_005c, asm = "s128.load32zero", args = [reg, reg, count])]
    S128Load32Zero,
    /// `d = s128.load64zero [a + n]` (memory 0).
    #[op(code = 0xcf6, fmt = I, ext = V, wasm = 0xfd_005d, asm = "s128.load64zero", args = [reg, reg, count])]
    S128Load64Zero,
    /// `d = ` vector `d` with a lane loaded from `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcf7, fmt = I, ext = V, wasm = 0xfd_0054, asm = "s128.load8lane", args = [reg, reg, pool])]
    S128Load8Lane,
    /// `d = ` vector `d` with a lane loaded from `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcf8, fmt = I, ext = V, wasm = 0xfd_0055, asm = "s128.load16lane", args = [reg, reg, pool])]
    S128Load16Lane,
    /// `d = ` vector `d` with a lane loaded from `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcf9, fmt = I, ext = V, wasm = 0xfd_0056, asm = "s128.load32lane", args = [reg, reg, pool])]
    S128Load32Lane,
    /// `d = ` vector `d` with a lane loaded from `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcfa, fmt = I, ext = V, wasm = 0xfd_0057, asm = "s128.load64lane", args = [reg, reg, pool])]
    S128Load64Lane,
    /// Store a lane of `d` to `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcfb, fmt = I, ext = V, wasm = 0xfd_0058, asm = "s128.store8lane", args = [reg, reg, pool])]
    S128Store8Lane,
    /// Store a lane of `d` to `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcfc, fmt = I, ext = V, wasm = 0xfd_0059, asm = "s128.store16lane", args = [reg, reg, pool])]
    S128Store16Lane,
    /// Store a lane of `d` to `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcfd, fmt = I, ext = V, wasm = 0xfd_005a, asm = "s128.store32lane", args = [reg, reg, pool])]
    S128Store32Lane,
    /// Store a lane of `d` to `[a + …]` by `#k` (memory, offset, lane).
    #[op(code = 0xcfe, fmt = I, ext = V, wasm = 0xfd_005b, asm = "s128.store64lane", args = [reg, reg, pool])]
    S128Store64Lane,
    /// `d = ` the v128 constant `#k`.
    #[op(code = 0xcff, fmt = U, ext = V, wasm = 0xfd_000c, asm = "s128.const", args = [reg, pool])]
    S128Const,
    // ---- E: WebAssembly exceptions (handlers are in the function's handler table) ----
    /// Throw tag `t` with the `n` values from `base`.
    #[op(code = 0xf00, fmt = R, ext = E, safepoint, asm = "throw.tag", args = [count, count, reg])]
    ThrowTag,
    /// Throw the exception reference `a`.
    #[op(code = 0xf01, fmt = R, ext = E, safepoint, wasm = 0xa, asm = "throw.ref", args = [none, reg, none])]
    ThrowRef,
}
