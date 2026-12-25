//! The scalar instructions of the bytecode as operations of the graph: an instruction means one thing (Discussion
//! #153), so the graph carries it as it is and these say the types it works on.

use j8bytecode::Op;

use crate::Rep;

/// A memory access: the bytes it touches, whether a narrow load is sign-extended and the type of the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub bytes: u8,
    pub signed: bool,
    pub rep: Rep,
}

impl Access {
    pub fn load(op: Op) -> Option<Self> {
        let (bytes, signed, rep) = match op {
            Op::I32Load => (4, false, Rep::I32),
            Op::I64Load => (8, false, Rep::I64),
            Op::F32Load => (4, false, Rep::F32),
            Op::F64Load => (8, false, Rep::F64),
            Op::I32Load8S => (1, true, Rep::I32),
            Op::I32Load8U => (1, false, Rep::I32),
            Op::I32Load16S => (2, true, Rep::I32),
            Op::I32Load16U => (2, false, Rep::I32),
            Op::I64Load8S => (1, true, Rep::I64),
            Op::I64Load8U => (1, false, Rep::I64),
            Op::I64Load16S => (2, true, Rep::I64),
            Op::I64Load16U => (2, false, Rep::I64),
            Op::I64Load32S => (4, true, Rep::I64),
            Op::I64Load32U => (4, false, Rep::I64),
            _ => return None,
        };
        Some(Access { bytes, signed, rep })
    }

    pub fn store(op: Op) -> Option<Self> {
        let (bytes, rep) = match op {
            Op::I32Store => (4, Rep::I32),
            Op::I64Store => (8, Rep::I64),
            Op::F32Store => (4, Rep::F32),
            Op::F64Store => (8, Rep::F64),
            Op::I32Store8 => (1, Rep::I32),
            Op::I32Store16 => (2, Rep::I32),
            Op::I64Store8 => (1, Rep::I64),
            Op::I64Store16 => (2, Rep::I64),
            Op::I64Store32 => (4, Rep::I64),
            _ => return None,
        };
        Some(Access { bytes, signed: false, rep })
    }

    /// Every bit of a word, as the machine keeps its own state.
    pub fn word() -> Self {
        Access { bytes: 8, signed: false, rep: Rep::I64 }
    }

    /// A whole value of type `rep`.
    pub fn whole(rep: Rep) -> Self {
        Access { bytes: if matches!(rep, Rep::I32 | Rep::F32) { 4 } else { 8 }, signed: false, rep }
    }
}

/// The types of a scalar instruction: what it reads its operands at and what it gives (`Bool` for a comparison).
/// `None` for an instruction that is not a computation on scalars.
pub fn scalar(op: Op) -> Option<(Rep, Rep)> {
    use Op as O;
    use Rep::{Bool, F32, F64, I32, I64};
    Some(match op {
        O::Add32 | O::Sub32 | O::Mul32 | O::And32 | O::Or32 | O::Xor32 | O::Shl32 | O::Sar32 | O::Shr32 | O::Rotl | O::Rotr | O::DivS | O::DivU | O::RemS | O::RemU => (I32, I32),
        O::Sext8 | O::Sext16 | O::Clz | O::Ctz | O::Popcnt => (I32, I32),
        O::Seq32 | O::Sne32 | O::Slt32 | O::SltU | O::Sgt32 | O::SgtU | O::Sle32 | O::SleU | O::Sge32 | O::SgeU | O::Eqz => (I32, Bool),
        O::Add64 | O::Sub64 | O::Mul64 | O::And64 | O::Or64 | O::Xor64 | O::Shl64 | O::Sar64 | O::Shr64 | O::Rotl64 | O::Rotr64 | O::DivS64 | O::DivU64 | O::RemS64 | O::RemU64 => (I64, I64),
        O::Sext8To64 | O::Sext16To64 | O::Sext32To64 | O::Clz64 | O::Ctz64 | O::Popcnt64 | O::RefAsNonNull => (I64, I64),
        O::Seq64 | O::Sne64 | O::Slt64 | O::SltU64 | O::Sgt64 | O::SgtU64 | O::Sle64 | O::SleU64 | O::Sge64 | O::SgeU64 | O::Eqz64 | O::RefEq | O::RefIsNull => (I64, Bool),
        O::WrapI64 => (I64, I32),
        O::ExtendI32S | O::ExtendI32U => (I32, I64),
        O::FAdd | O::FSub | O::FMul | O::FDiv | O::FNeg | O::FAbs | O::FCopySign | O::FMin | O::FMax | O::FSqrt | O::FCeil | O::FFloor | O::FTrunc | O::FNearest => (F64, F64),
        O::F32Add | O::F32Sub | O::F32Mul | O::F32Div | O::F32Neg | O::F32Abs | O::F32CopySign | O::F32Min | O::F32Max | O::F32Sqrt | O::F32Ceil | O::F32Floor | O::F32Trunc | O::F32Nearest => {
            (F32, F32)
        }
        O::FEq | O::FNe | O::FLt | O::FGt | O::FLe | O::FGe => (F64, Bool),
        O::F32Eq | O::F32Ne | O::F32Lt | O::F32Gt | O::F32Le | O::F32Ge => (F32, Bool),
        O::F32SConvertI32 | O::F32UConvertI32 | O::F32ReinterpretI32 => (I32, F32),
        O::F64SConvertI32 | O::F64UConvertI32 => (I32, F64),
        O::F32SConvertI64 | O::F32UConvertI64 => (I64, F32),
        O::F64SConvertI64 | O::F64UConvertI64 | O::F64ReinterpretI64 => (I64, F64),
        O::F32ConvertF64 => (F64, F32),
        O::F64ConvertF32 => (F32, F64),
        O::I32ReinterpretF32 | O::I32SConvertF32 | O::I32UConvertF32 | O::I32SConvertSatF32 | O::I32UConvertSatF32 => (F32, I32),
        O::I32SConvertF64 | O::I32UConvertF64 | O::I32SConvertSatF64 | O::I32UConvertSatF64 => (F64, I32),
        O::I64SConvertF32 | O::I64UConvertF32 | O::I64SConvertSatF32 | O::I64UConvertSatF32 => (F32, I64),
        O::I64ReinterpretF64 | O::I64SConvertF64 | O::I64UConvertF64 | O::I64SConvertSatF64 | O::I64UConvertSatF64 => (F64, I64),
        _ => return None,
    })
}
