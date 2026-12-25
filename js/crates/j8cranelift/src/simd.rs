//! The instructions on vectors. A `v128` is a pair of registers; the vector that a pair came from is remembered to the
//! end of the block, so that a chain of vector instructions does not take it apart.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32X4, F64X2, I8, I8X16, I16, I16X8, I32, I32X4, I64, I64X2};
use cranelift_codegen::ir::{ConstantData, Endianness, InstBuilder, MemFlagsData, Type, Value};
use j8bytecode::{Constant, Insn, Op};

use crate::translate::Translator;

impl Translator<'_> {
    /// The vector in registers `r` and `r + 1`, in lanes of type `t`.
    fn lanes(&mut self, r: usize, t: Type) -> Option<Value> {
        let pair = (self.get(r)?, self.get(r + 1)?);
        let v = if let Some(&v) = self.vectors.get(&pair) {
            v
        } else {
            let low = self.b.ins().scalar_to_vector(I64X2, pair.0);
            let v = self.b.ins().insertlane(low, pair.1, 1);
            self.vectors.insert(pair, v);
            v
        };
        Some(self.cast(v, t))
    }

    fn cast(&mut self, v: Value, t: Type) -> Value {
        if self.b.func.dfg.value_type(v) == t {
            return v;
        }
        self.b.ins().bitcast(t, MemFlagsData::new().with_endianness(Endianness::Little), v)
    }

    fn put_lanes(&mut self, r: usize, v: Value) -> Option<()> {
        let v = self.cast(v, I64X2);
        let pair = (self.b.ins().extractlane(v, 0), self.b.ins().extractlane(v, 1));
        self.vectors.insert(pair, v);
        self.put(r, pair.0)?;
        self.put(r + 1, pair.1)
    }

    fn zero(&mut self, t: Type) -> Value {
        self.vector_constant(t, &[0; 16])
    }

    fn vector_constant(&mut self, t: Type, bytes: &[u8; 16]) -> Value {
        let k = self.b.func.dfg.constants.insert(ConstantData::from(&bytes[..]));
        self.b.ins().vconst(t, k)
    }

    /// `x` where a lane of `mask` is set, else `y`.
    fn choose(&mut self, mask: Value, x: Value, y: Value) -> Value {
        let t = self.b.func.dfg.value_type(x);
        let mask = self.cast(mask, t);
        self.b.ins().bitselect(mask, x, y)
    }

    /// Translates `op` if it works on vectors. The outer `None` gives the function up.
    #[expect(clippy::option_option, reason = "one for the function, one for the instruction")]
    pub fn vector(&mut self, op: Op, w: Insn) -> Option<Option<()>> {
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        if self.f.memory64.is_some() && matches!(op, Op::S128LoadMem | Op::S128StoreMem) || Self::loads(op).is_some() {
            if self.f.memory64.is_none() {
                return None;
            }
            return self.vector_access(op, d, a, u64::from(w.b()), 0).map(Some);
        }
        if Self::lane(op).is_some() {
            let Some(&Constant::MemArg(m)) = self.f.code.constants.get(b) else { return None };
            if m.memory != 0 || self.f.memory64.is_none() || i32::try_from(m.offset).is_err() {
                return Some(None);
            }
            return self.vector_access(op, d, a, m.offset, m.lane).map(Some);
        }
        let made = match self.scalar_result(op, a, b)? {
            Some(v) => {
                self.write(d, v)?;
                return Some(Some(()));
            }
            None => match self.one(op, w)? {
                Some(v) => Some(v),
                None => self.two(op, d, a, b)?,
            },
        };
        match made {
            Some(v) => self.put_lanes(d, v).map(Some),
            None => Some(None),
        }
    }

    /// Instructions on a vector that give a number.
    #[expect(clippy::option_option, reason = "as `vector`")]
    fn scalar_result(&mut self, op: Op, a: usize, b: usize) -> Option<Option<Value>> {
        let t = match op {
            Op::V128AnyTrue | Op::I8x16AllTrue | Op::I8x16BitMask | Op::I8x16ExtractLaneS | Op::I8x16ExtractLaneU => I8X16,
            Op::I16x8AllTrue | Op::I16x8BitMask | Op::I16x8ExtractLaneS | Op::I16x8ExtractLaneU => I16X8,
            Op::I32x4AllTrue | Op::I32x4BitMask | Op::I32x4ExtractLane | Op::F32x4ExtractLane => I32X4,
            Op::I64x2AllTrue | Op::I64x2BitMask | Op::I64x2ExtractLane | Op::F64x2ExtractLane => I64X2,
            _ => return Some(None),
        };
        let x = self.lanes(a, t)?;
        Some(Some(match op {
            Op::V128AnyTrue => self.b.ins().vany_true(x),
            Op::I8x16AllTrue | Op::I16x8AllTrue | Op::I32x4AllTrue | Op::I64x2AllTrue => self.b.ins().vall_true(x),
            Op::I8x16BitMask | Op::I16x8BitMask | Op::I32x4BitMask | Op::I64x2BitMask => self.b.ins().vhigh_bits(I32, x),
            _ => {
                let v = self.b.ins().extractlane(x, u8::try_from(b).ok()?);
                if matches!(op, Op::I8x16ExtractLaneS | Op::I16x8ExtractLaneS) { self.b.ins().sextend(I32, v) } else { v }
            }
        }))
    }

    /// Instructions that make a vector of one vector or of a number.
    #[expect(clippy::option_option, reason = "as `vector`")]
    fn one(&mut self, op: Op, w: Insn) -> Option<Option<Value>> {
        let a = usize::from(w.a());
        let (from, number) = match op {
            Op::S128Const => {
                let Some(Constant::V128(bytes)) = self.f.code.constants.get(usize::try_from(w.imm32()).ok()?) else { return None };
                return Some(Some(self.vector_constant(I8X16, bytes)));
            }
            Op::I8x16Splat => (I8X16, Some(I8)),
            Op::I16x8Splat => (I16X8, Some(I16)),
            Op::I32x4Splat | Op::F32x4Splat => (I32X4, Some(I32)),
            Op::I64x2Splat | Op::F64x2Splat => (I64X2, Some(I64)),
            Op::S128Not | Op::I8x16Abs | Op::I8x16Neg | Op::I8x16Popcnt => (I8X16, None),
            Op::I16x8ExtAddPairwiseI8x16S | Op::I16x8ExtAddPairwiseI8x16U => (I8X16, None),
            Op::I16x8SConvertI8x16Low | Op::I16x8SConvertI8x16High | Op::I16x8UConvertI8x16Low | Op::I16x8UConvertI8x16High => (I8X16, None),
            Op::I16x8Abs | Op::I16x8Neg | Op::I32x4ExtAddPairwiseI16x8S | Op::I32x4ExtAddPairwiseI16x8U => (I16X8, None),
            Op::I32x4SConvertI16x8Low | Op::I32x4SConvertI16x8High | Op::I32x4UConvertI16x8Low | Op::I32x4UConvertI16x8High => (I16X8, None),
            Op::I32x4Abs | Op::I32x4Neg | Op::F32x4SConvertI32x4 | Op::F32x4UConvertI32x4 | Op::F64x2ConvertLowI32x4S | Op::F64x2ConvertLowI32x4U => (I32X4, None),
            Op::I64x2SConvertI32x4Low | Op::I64x2SConvertI32x4High | Op::I64x2UConvertI32x4Low | Op::I64x2UConvertI32x4High => (I32X4, None),
            Op::I64x2Abs | Op::I64x2Neg => (I64X2, None),
            Op::F32x4Abs | Op::F32x4Neg | Op::F32x4Sqrt | Op::F32x4Ceil | Op::F32x4Floor | Op::F32x4Trunc | Op::F32x4NearestInt => (F32X4, None),
            Op::I32x4SConvertF32x4 | Op::I32x4UConvertF32x4 | Op::I32x4RelaxedTruncF32x4S | Op::I32x4RelaxedTruncF32x4U | Op::F64x2PromoteLowF32x4 => (F32X4, None),
            Op::F64x2Abs | Op::F64x2Neg | Op::F64x2Sqrt | Op::F64x2Ceil | Op::F64x2Floor | Op::F64x2Trunc | Op::F64x2NearestInt | Op::F32x4DemoteF64x2Zero => (F64X2, None),
            Op::I32x4TruncSatF64x2SZero | Op::I32x4TruncSatF64x2UZero | Op::I32x4RelaxedTruncF64x2SZero | Op::I32x4RelaxedTruncF64x2UZero => (F64X2, None),
            _ => return Some(None),
        };
        if let Some(t) = number {
            let word = self.get(a)?;
            let x = if t == I64 { word } else { self.b.ins().ireduce(t, word) };
            return Some(Some(self.b.ins().splat(from, x)));
        }
        let x = self.lanes(a, from)?;
        let i = self.b.ins();
        Some(Some(match op {
            Op::S128Not => i.bnot(x),
            Op::I8x16Abs | Op::I16x8Abs | Op::I32x4Abs | Op::I64x2Abs => i.iabs(x),
            Op::I8x16Neg | Op::I16x8Neg | Op::I32x4Neg | Op::I64x2Neg => i.ineg(x),
            Op::I8x16Popcnt => i.popcnt(x),
            Op::I16x8SConvertI8x16Low | Op::I32x4SConvertI16x8Low | Op::I64x2SConvertI32x4Low => i.swiden_low(x),
            Op::I16x8SConvertI8x16High | Op::I32x4SConvertI16x8High | Op::I64x2SConvertI32x4High => i.swiden_high(x),
            Op::I16x8UConvertI8x16Low | Op::I32x4UConvertI16x8Low | Op::I64x2UConvertI32x4Low => i.uwiden_low(x),
            Op::I16x8UConvertI8x16High | Op::I32x4UConvertI16x8High | Op::I64x2UConvertI32x4High => i.uwiden_high(x),
            Op::I16x8ExtAddPairwiseI8x16S | Op::I32x4ExtAddPairwiseI16x8S => {
                let (low, high) = (i.swiden_low(x), self.b.ins().swiden_high(x));
                self.b.ins().iadd_pairwise(low, high)
            }
            Op::I16x8ExtAddPairwiseI8x16U | Op::I32x4ExtAddPairwiseI16x8U => {
                let (low, high) = (i.uwiden_low(x), self.b.ins().uwiden_high(x));
                self.b.ins().iadd_pairwise(low, high)
            }
            Op::F32x4Abs | Op::F64x2Abs => i.fabs(x),
            Op::F32x4Neg | Op::F64x2Neg => i.fneg(x),
            Op::F32x4Sqrt | Op::F64x2Sqrt => i.sqrt(x),
            Op::F32x4Ceil | Op::F64x2Ceil => i.ceil(x),
            Op::F32x4Floor | Op::F64x2Floor => i.floor(x),
            Op::F32x4Trunc | Op::F64x2Trunc => i.trunc(x),
            Op::F32x4NearestInt | Op::F64x2NearestInt => i.nearest(x),
            Op::F32x4SConvertI32x4 => i.fcvt_from_sint(F32X4, x),
            Op::F32x4UConvertI32x4 => i.fcvt_from_uint(F32X4, x),
            Op::F64x2ConvertLowI32x4S => {
                let x = i.swiden_low(x);
                self.b.ins().fcvt_from_sint(F64X2, x)
            }
            Op::F64x2ConvertLowI32x4U => {
                let x = i.uwiden_low(x);
                self.b.ins().fcvt_from_uint(F64X2, x)
            }
            Op::F32x4DemoteF64x2Zero => i.fvdemote(x),
            Op::F64x2PromoteLowF32x4 => i.fvpromote_low(x),
            Op::I32x4SConvertF32x4 | Op::I32x4RelaxedTruncF32x4S => i.fcvt_to_sint_sat(I32X4, x),
            Op::I32x4UConvertF32x4 | Op::I32x4RelaxedTruncF32x4U => i.fcvt_to_uint_sat(I32X4, x),
            Op::I32x4TruncSatF64x2SZero | Op::I32x4RelaxedTruncF64x2SZero => {
                let (x, zero) = (i.fcvt_to_sint_sat(I64X2, x), self.zero(I64X2));
                self.b.ins().snarrow(x, zero)
            }
            Op::I32x4TruncSatF64x2UZero | Op::I32x4RelaxedTruncF64x2UZero => {
                let (x, zero) = (i.fcvt_to_uint_sat(I64X2, x), self.zero(I64X2));
                self.b.ins().uunarrow(x, zero)
            }
            _ => return None,
        }))
    }

    /// The lanes that an instruction on two or three vectors, or on a vector and a number, reads.
    fn operands(op: Op) -> Option<Type> {
        Some(match op {
            Op::I8x16Swizzle | Op::I8x16RelaxedSwizzle | Op::I8x16Shuffle | Op::S128And | Op::S128AndNot | Op::S128Or | Op::S128Xor | Op::S128Select => I8X16,
            Op::I8x16RelaxedLaneSelect | Op::I16x8RelaxedLaneSelect | Op::I32x4RelaxedLaneSelect | Op::I64x2RelaxedLaneSelect => I8X16,
            Op::I8x16Eq | Op::I8x16Ne | Op::I8x16LtS | Op::I8x16LtU | Op::I8x16GtS | Op::I8x16GtU | Op::I8x16LeS | Op::I8x16LeU | Op::I8x16GeS | Op::I8x16GeU => I8X16,
            Op::I8x16Shl | Op::I8x16ShrS | Op::I8x16ShrU | Op::I8x16Add | Op::I8x16AddSatS | Op::I8x16AddSatU | Op::I8x16Sub | Op::I8x16SubSatS | Op::I8x16SubSatU => I8X16,
            Op::I8x16MinS | Op::I8x16MinU | Op::I8x16MaxS | Op::I8x16MaxU | Op::I8x16RoundingAverageU | Op::I8x16ReplaceLane => I8X16,
            Op::I16x8ExtMulLowI8x16S | Op::I16x8ExtMulHighI8x16S | Op::I16x8ExtMulLowI8x16U | Op::I16x8ExtMulHighI8x16U => I8X16,
            Op::I16x8Eq | Op::I16x8Ne | Op::I16x8LtS | Op::I16x8LtU | Op::I16x8GtS | Op::I16x8GtU | Op::I16x8LeS | Op::I16x8LeU | Op::I16x8GeS | Op::I16x8GeU => I16X8,
            Op::I16x8Shl | Op::I16x8ShrS | Op::I16x8ShrU | Op::I16x8Add | Op::I16x8AddSatS | Op::I16x8AddSatU | Op::I16x8Sub | Op::I16x8SubSatS | Op::I16x8SubSatU => I16X8,
            Op::I16x8Mul | Op::I16x8MinS | Op::I16x8MinU | Op::I16x8MaxS | Op::I16x8MaxU | Op::I16x8RoundingAverageU | Op::I16x8ReplaceLane => I16X8,
            Op::I16x8Q15MulRSatS | Op::I16x8RelaxedQ15MulRS | Op::I8x16SConvertI16x8 | Op::I8x16UConvertI16x8 | Op::I32x4DotI16x8S => I16X8,
            Op::I32x4ExtMulLowI16x8S | Op::I32x4ExtMulHighI16x8S | Op::I32x4ExtMulLowI16x8U | Op::I32x4ExtMulHighI16x8U => I16X8,
            Op::I32x4Eq | Op::I32x4Ne | Op::I32x4LtS | Op::I32x4LtU | Op::I32x4GtS | Op::I32x4GtU | Op::I32x4LeS | Op::I32x4LeU | Op::I32x4GeS | Op::I32x4GeU => I32X4,
            Op::I32x4Shl | Op::I32x4ShrS | Op::I32x4ShrU | Op::I32x4Add | Op::I32x4Sub | Op::I32x4Mul | Op::I32x4MinS | Op::I32x4MinU | Op::I32x4MaxS | Op::I32x4MaxU => I32X4,
            Op::I16x8SConvertI32x4 | Op::I16x8UConvertI32x4 | Op::I32x4ReplaceLane | Op::F32x4ReplaceLane => I32X4,
            Op::I64x2ExtMulLowI32x4S | Op::I64x2ExtMulHighI32x4S | Op::I64x2ExtMulLowI32x4U | Op::I64x2ExtMulHighI32x4U => I32X4,
            Op::I64x2Eq | Op::I64x2Ne | Op::I64x2LtS | Op::I64x2GtS | Op::I64x2LeS | Op::I64x2GeS | Op::I64x2ReplaceLane | Op::F64x2ReplaceLane => I64X2,
            Op::I64x2Shl | Op::I64x2ShrS | Op::I64x2ShrU | Op::I64x2Add | Op::I64x2Sub | Op::I64x2Mul => I64X2,
            Op::F32x4Eq | Op::F32x4Ne | Op::F32x4Lt | Op::F32x4Gt | Op::F32x4Le | Op::F32x4Ge | Op::F32x4Qfma | Op::F32x4Qfms => F32X4,
            Op::F32x4Add | Op::F32x4Sub | Op::F32x4Mul | Op::F32x4Div | Op::F32x4Min | Op::F32x4Max | Op::F32x4RelaxedMin | Op::F32x4RelaxedMax | Op::F32x4Pmin | Op::F32x4Pmax => F32X4,
            Op::F64x2Eq | Op::F64x2Ne | Op::F64x2Lt | Op::F64x2Gt | Op::F64x2Le | Op::F64x2Ge | Op::F64x2Qfma | Op::F64x2Qfms => F64X2,
            Op::F64x2Add | Op::F64x2Sub | Op::F64x2Mul | Op::F64x2Div | Op::F64x2Min | Op::F64x2Max | Op::F64x2RelaxedMin | Op::F64x2RelaxedMax | Op::F64x2Pmin | Op::F64x2Pmax => F64X2,
            _ => return None,
        })
    }

    #[expect(clippy::option_option, reason = "as `vector`")]
    fn two(&mut self, op: Op, d: usize, a: usize, b: usize) -> Option<Option<Value>> {
        let Some(t) = Self::operands(op) else { return Some(None) };
        match op {
            Op::I8x16Shuffle => {
                let Some(Constant::V128(lanes)) = self.f.code.constants.get(b) else { return None };
                let mask = self.b.func.dfg.immediates.push(ConstantData::from(&lanes[..]));
                let (x, y) = (self.lanes(a, t)?, self.lanes(d, t)?);
                return Some(Some(self.b.ins().shuffle(x, y, mask)));
            }
            Op::I8x16ReplaceLane | Op::I16x8ReplaceLane | Op::I32x4ReplaceLane | Op::I64x2ReplaceLane | Op::F32x4ReplaceLane | Op::F64x2ReplaceLane => {
                let (x, word) = (self.lanes(d, t)?, self.get(a)?);
                let y = if t == I64X2 { word } else { self.b.ins().ireduce(t.lane_type(), word) };
                return Some(Some(self.b.ins().insertlane(x, y, u8::try_from(b).ok()?)));
            }
            Op::I8x16Shl | Op::I16x8Shl | Op::I32x4Shl | Op::I64x2Shl => {
                let (x, n) = (self.lanes(a, t)?, self.read(b, I32)?);
                return Some(Some(self.b.ins().ishl(x, n)));
            }
            Op::I8x16ShrS | Op::I16x8ShrS | Op::I32x4ShrS | Op::I64x2ShrS => {
                let (x, n) = (self.lanes(a, t)?, self.read(b, I32)?);
                return Some(Some(self.b.ins().sshr(x, n)));
            }
            Op::I8x16ShrU | Op::I16x8ShrU | Op::I32x4ShrU | Op::I64x2ShrU => {
                let (x, n) = (self.lanes(a, t)?, self.read(b, I32)?);
                return Some(Some(self.b.ins().ushr(x, n)));
            }
            _ => {}
        }
        let (x, y) = (self.lanes(a, t)?, self.lanes(b, t)?);
        if let Some(c) = Self::order(op) {
            return Some(Some(self.b.ins().icmp(c, x, y)));
        }
        let i = self.b.ins();
        Some(Some(match op {
            Op::I8x16Swizzle | Op::I8x16RelaxedSwizzle => i.swizzle(x, y),
            Op::S128And => i.band(x, y),
            Op::S128AndNot => i.band_not(x, y),
            Op::S128Or => i.bor(x, y),
            Op::S128Xor => i.bxor(x, y),
            Op::S128Select | Op::I8x16RelaxedLaneSelect | Op::I16x8RelaxedLaneSelect | Op::I32x4RelaxedLaneSelect | Op::I64x2RelaxedLaneSelect => {
                let mask = self.lanes(d, t)?;
                self.b.ins().bitselect(mask, x, y)
            }
            Op::I8x16Add | Op::I16x8Add | Op::I32x4Add | Op::I64x2Add => i.iadd(x, y),
            Op::I8x16Sub | Op::I16x8Sub | Op::I32x4Sub | Op::I64x2Sub => i.isub(x, y),
            Op::I16x8Mul | Op::I32x4Mul | Op::I64x2Mul => i.imul(x, y),
            Op::I8x16AddSatS | Op::I16x8AddSatS => i.sadd_sat(x, y),
            Op::I8x16AddSatU | Op::I16x8AddSatU => i.uadd_sat(x, y),
            Op::I8x16SubSatS | Op::I16x8SubSatS => i.ssub_sat(x, y),
            Op::I8x16SubSatU | Op::I16x8SubSatU => i.usub_sat(x, y),
            Op::I8x16MinS | Op::I16x8MinS | Op::I32x4MinS => i.smin(x, y),
            Op::I8x16MinU | Op::I16x8MinU | Op::I32x4MinU => i.umin(x, y),
            Op::I8x16MaxS | Op::I16x8MaxS | Op::I32x4MaxS => i.smax(x, y),
            Op::I8x16MaxU | Op::I16x8MaxU | Op::I32x4MaxU => i.umax(x, y),
            Op::I8x16RoundingAverageU | Op::I16x8RoundingAverageU => i.avg_round(x, y),
            Op::I16x8Q15MulRSatS | Op::I16x8RelaxedQ15MulRS => i.sqmul_round_sat(x, y),
            Op::I8x16SConvertI16x8 | Op::I16x8SConvertI32x4 => i.snarrow(x, y),
            Op::I8x16UConvertI16x8 | Op::I16x8UConvertI32x4 => i.unarrow(x, y),
            Op::I16x8ExtMulLowI8x16S | Op::I32x4ExtMulLowI16x8S | Op::I64x2ExtMulLowI32x4S => {
                let (x, y) = (i.swiden_low(x), self.b.ins().swiden_low(y));
                self.b.ins().imul(x, y)
            }
            Op::I16x8ExtMulHighI8x16S | Op::I32x4ExtMulHighI16x8S | Op::I64x2ExtMulHighI32x4S => {
                let (x, y) = (i.swiden_high(x), self.b.ins().swiden_high(y));
                self.b.ins().imul(x, y)
            }
            Op::I16x8ExtMulLowI8x16U | Op::I32x4ExtMulLowI16x8U | Op::I64x2ExtMulLowI32x4U => {
                let (x, y) = (i.uwiden_low(x), self.b.ins().uwiden_low(y));
                self.b.ins().imul(x, y)
            }
            Op::I16x8ExtMulHighI8x16U | Op::I32x4ExtMulHighI16x8U | Op::I64x2ExtMulHighI32x4U => {
                let (x, y) = (i.uwiden_high(x), self.b.ins().uwiden_high(y));
                self.b.ins().imul(x, y)
            }
            Op::I32x4DotI16x8S => {
                let (x0, y0) = (i.swiden_low(x), self.b.ins().swiden_low(y));
                let (x1, y1) = (self.b.ins().swiden_high(x), self.b.ins().swiden_high(y));
                let (low, high) = (self.b.ins().imul(x0, y0), self.b.ins().imul(x1, y1));
                self.b.ins().iadd_pairwise(low, high)
            }
            Op::F32x4Eq | Op::F64x2Eq => i.fcmp(FloatCC::Equal, x, y),
            Op::F32x4Ne | Op::F64x2Ne => i.fcmp(FloatCC::NotEqual, x, y),
            Op::F32x4Lt | Op::F64x2Lt => i.fcmp(FloatCC::LessThan, x, y),
            Op::F32x4Gt | Op::F64x2Gt => i.fcmp(FloatCC::GreaterThan, x, y),
            Op::F32x4Le | Op::F64x2Le => i.fcmp(FloatCC::LessThanOrEqual, x, y),
            Op::F32x4Ge | Op::F64x2Ge => i.fcmp(FloatCC::GreaterThanOrEqual, x, y),
            Op::F32x4Add | Op::F64x2Add => i.fadd(x, y),
            Op::F32x4Sub | Op::F64x2Sub => i.fsub(x, y),
            Op::F32x4Mul | Op::F64x2Mul => i.fmul(x, y),
            Op::F32x4Div | Op::F64x2Div => i.fdiv(x, y),
            Op::F32x4Min | Op::F64x2Min | Op::F32x4RelaxedMin | Op::F64x2RelaxedMin => i.fmin(x, y),
            Op::F32x4Max | Op::F64x2Max | Op::F32x4RelaxedMax | Op::F64x2RelaxedMax => i.fmax(x, y),
            Op::F32x4Pmin | Op::F64x2Pmin => {
                let less = i.fcmp(FloatCC::LessThan, y, x);
                self.choose(less, y, x)
            }
            Op::F32x4Pmax | Op::F64x2Pmax => {
                let less = i.fcmp(FloatCC::LessThan, x, y);
                self.choose(less, y, x)
            }
            Op::F32x4Qfma | Op::F64x2Qfma => {
                let z = self.lanes(d, t)?;
                self.b.ins().fma(x, y, z)
            }
            Op::F32x4Qfms | Op::F64x2Qfms => {
                let (x, z) = (i.fneg(x), self.lanes(d, t)?);
                self.b.ins().fma(x, y, z)
            }
            _ => return None,
        }))
    }

    /// The condition of a comparison of integer lanes.
    fn order(op: Op) -> Option<IntCC> {
        Some(match op {
            Op::I8x16Eq | Op::I16x8Eq | Op::I32x4Eq | Op::I64x2Eq => IntCC::Equal,
            Op::I8x16Ne | Op::I16x8Ne | Op::I32x4Ne | Op::I64x2Ne => IntCC::NotEqual,
            Op::I8x16LtS | Op::I16x8LtS | Op::I32x4LtS | Op::I64x2LtS => IntCC::SignedLessThan,
            Op::I8x16LtU | Op::I16x8LtU | Op::I32x4LtU => IntCC::UnsignedLessThan,
            Op::I8x16GtS | Op::I16x8GtS | Op::I32x4GtS | Op::I64x2GtS => IntCC::SignedGreaterThan,
            Op::I8x16GtU | Op::I16x8GtU | Op::I32x4GtU => IntCC::UnsignedGreaterThan,
            Op::I8x16LeS | Op::I16x8LeS | Op::I32x4LeS | Op::I64x2LeS => IntCC::SignedLessThanOrEqual,
            Op::I8x16LeU | Op::I16x8LeU | Op::I32x4LeU => IntCC::UnsignedLessThanOrEqual,
            Op::I8x16GeS | Op::I16x8GeS | Op::I32x4GeS | Op::I64x2GeS => IntCC::SignedGreaterThanOrEqual,
            Op::I8x16GeU | Op::I16x8GeU | Op::I32x4GeU => IntCC::UnsignedGreaterThanOrEqual,
            _ => return None,
        })
    }

    // ---- memory ----

    /// The bytes an instruction loads to make a whole vector of.
    fn loads(op: Op) -> Option<u8> {
        Some(match op {
            Op::S128Load8Splat => 1,
            Op::S128Load16Splat => 2,
            Op::S128Load32Splat | Op::S128Load32Zero => 4,
            Op::S128Load64Splat | Op::S128Load64Zero => 8,
            Op::S128Load8x8S | Op::S128Load8x8U | Op::S128Load16x4S | Op::S128Load16x4U | Op::S128Load32x2S | Op::S128Load32x2U => 8,
            _ => return None,
        })
    }

    /// The vector that an instruction moves one lane of, and whether it stores it.
    fn lane(op: Op) -> Option<(Type, bool)> {
        Some(match op {
            Op::S128Load8Lane => (I8X16, false),
            Op::S128Load16Lane => (I16X8, false),
            Op::S128Load32Lane => (I32X4, false),
            Op::S128Load64Lane => (I64X2, false),
            Op::S128Store8Lane => (I8X16, true),
            Op::S128Store16Lane => (I16X8, true),
            Op::S128Store32Lane => (I32X4, true),
            Op::S128Store64Lane => (I64X2, true),
            _ => return None,
        })
    }

    /// A load or store of the vector in register `d`, or of one lane, at the index in register `a` and `offset`.
    pub fn vector_access(&mut self, op: Op, d: usize, a: usize, offset: u64, lane: u8) -> Option<()> {
        let flags = MemFlagsData::new().with_notrap();
        if let Some((t, store)) = Self::lane(op) {
            let x = self.lanes(d, t)?;
            let (at, offset) = self.address(a, offset, u8::try_from(t.lane_type().bytes()).ok()?)?;
            if store {
                let v = self.b.ins().extractlane(x, lane);
                self.b.ins().store(flags, v, at, offset);
                return Some(());
            }
            let v = self.b.ins().load(t.lane_type(), flags, at, offset);
            let v = self.b.ins().insertlane(x, v, lane);
            return self.put_lanes(d, v);
        }
        if op == Op::S128StoreMem {
            let v = self.lanes(d, I8X16)?;
            let (at, offset) = self.address(a, offset, 16)?;
            self.b.ins().store(flags, v, at, offset);
            return Some(());
        }
        let size = if op == Op::S128LoadMem { 16 } else { Self::loads(op)? };
        let (at, offset) = self.address(a, offset, size)?;
        let i = self.b.ins();
        let v = match op {
            Op::S128LoadMem => i.load(I8X16, flags, at, offset),
            Op::S128Load8x8S => i.sload8x8(flags, at, offset),
            Op::S128Load8x8U => i.uload8x8(flags, at, offset),
            Op::S128Load16x4S => i.sload16x4(flags, at, offset),
            Op::S128Load16x4U => i.uload16x4(flags, at, offset),
            Op::S128Load32x2S => i.sload32x2(flags, at, offset),
            Op::S128Load32x2U => i.uload32x2(flags, at, offset),
            Op::S128Load32Zero => {
                let v = i.load(I32, flags, at, offset);
                self.b.ins().scalar_to_vector(I32X4, v)
            }
            Op::S128Load64Zero => {
                let v = i.load(I64, flags, at, offset);
                self.b.ins().scalar_to_vector(I64X2, v)
            }
            _ => {
                let t = match size {
                    1 => I8X16,
                    2 => I16X8,
                    4 => I32X4,
                    _ => I64X2,
                };
                let v = i.load(t.lane_type(), flags, at, offset);
                self.b.ins().splat(t, v)
            }
        };
        self.put_lanes(d, v)
    }
}
