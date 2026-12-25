//! Constant expressions (global, table, element and segment-offset initializers): each becomes a small function
//! of the module's `inits` returning its one value.

use alloc::format;
use alloc::vec::Vec;

use j8bytecode::{Constant, Op, WasmCompositeType, WasmFunction, WasmImportKind, WasmStorageType, WasmValType};
use wasmparser::{ConstExpr, Operator};

use super::emit::Emitter;
use super::{Convert, ModuleBuilder, WasmError};

impl ModuleBuilder<'_> {
    fn global_width(&self, g: u32) -> u32 {
        let imported = self.module.imports.iter().filter_map(|i| match &i.kind {
            WasmImportKind::Global(t) => Some(t.content),
            _ => None,
        });
        let content = imported.chain(self.module.globals.iter().map(|x| x.ty.content)).nth(g as usize);
        if content == Some(WasmValType::V128) { 2 } else { 1 }
    }

    fn storage_width(s: WasmStorageType) -> u32 {
        if s == WasmStorageType::Val(WasmValType::V128) { 2 } else { 1 }
    }

    /// The widths of the fields of struct type `ty`.
    fn struct_widths(&self, ty: u32) -> Vec<u32> {
        match self.module.types.get(ty as usize).map(|t| &t.composite) {
            Some(WasmCompositeType::Struct(fs)) => fs.iter().map(|f| Self::storage_width(f.storage)).collect(),
            _ => Vec::new(),
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm per constant-expression operator")]
    pub(super) fn init(&mut self, expr: &ConstExpr<'_>) -> Result<u32, WasmError> {
        let mut e = Emitter::new(0, false);
        // The register of each operand, and one past the top.
        let mut at: Vec<u32> = alloc::vec![0];
        let push = |at: &mut Vec<u32>, e: &mut Emitter, w: u32| -> u32 {
            let r = at[at.len() - 1];
            at.push(r + w);
            e.touch(r + w);
            r
        };
        let mut ops = expr.get_operators_reader();
        while !ops.eof() {
            let (op, pos) = ops.read_with_offset()?;
            let pos = usize::try_from(pos).unwrap_or(usize::MAX);
            let h = at.len() - 1;
            match op {
                Operator::End => {}
                Operator::I32Const { value } => {
                    let d = push(&mut at, &mut e, 1);
                    e.wide(Op::LoadInt32, d, value.cast_unsigned());
                }
                Operator::I64Const { value } => {
                    let d = push(&mut at, &mut e, 1);
                    let k = e.constant(Constant::Bits(value.cast_unsigned()));
                    e.wide(Op::LoadBits, d, k);
                }
                Operator::F32Const { value } => {
                    let d = push(&mut at, &mut e, 1);
                    e.wide(Op::LoadInt32, d, value.bits());
                }
                Operator::F64Const { value } => {
                    let d = push(&mut at, &mut e, 1);
                    let k = e.constant(Constant::Bits(value.bits()));
                    e.wide(Op::LoadBits, d, k);
                }
                Operator::V128Const { value } => {
                    let d = push(&mut at, &mut e, 2);
                    let k = e.constant(Constant::V128(value.i128().to_le_bytes()));
                    e.wide(Op::S128Const, d, k);
                }
                Operator::GlobalGet { global_index } => {
                    let w = self.global_width(global_index);
                    let d = push(&mut at, &mut e, w);
                    e.wide(Op::GlobalGet, d, global_index);
                }
                Operator::RefNull { hty } => {
                    let d = push(&mut at, &mut e, 1);
                    let r = wasmparser::RefType::new(true, hty).map_or(j8bytecode::WasmRefType { nullable: true, heap: j8bytecode::WasmHeapType::None }, Convert::convert);
                    let k = e.constant(Constant::RefType(r));
                    e.wide(Op::RefNull, d, k);
                }
                Operator::RefFunc { function_index } => {
                    let d = push(&mut at, &mut e, 1);
                    e.wide(Op::RefFunc, d, function_index);
                }
                Operator::I32Add | Operator::I32Sub | Operator::I32Mul | Operator::I64Add | Operator::I64Sub | Operator::I64Mul => {
                    let o = match op {
                        Operator::I32Add => Op::Add32,
                        Operator::I32Sub => Op::Sub32,
                        Operator::I32Mul => Op::Mul32,
                        Operator::I64Add => Op::Add64,
                        Operator::I64Sub => Op::Sub64,
                        _ => Op::Mul64,
                    };
                    let (x, y) = (at[h - 2], at[h - 1]);
                    e.op(o, x, x, y);
                    at.pop();
                }
                Operator::RefI31 | Operator::AnyConvertExtern | Operator::ExternConvertAny => {
                    let o = match op {
                        Operator::RefI31 => Op::RefI31,
                        Operator::AnyConvertExtern => Op::AnyConvertExtern,
                        _ => Op::ExternConvertAny,
                    };
                    let x = at[h - 1];
                    e.op(o, x, x, 0);
                }
                Operator::StructNew { struct_type_index } => {
                    let n = self.struct_widths(struct_type_index).len();
                    let base = at[h - n];
                    let k = e.constant(Constant::Type(struct_type_index));
                    e.op(Op::StructNew, k, u32::try_from(n).unwrap_or(0), base);
                    at.truncate(h - n + 1);
                    push(&mut at, &mut e, 1);
                }
                Operator::StructNewDefault { struct_type_index } => {
                    let d = push(&mut at, &mut e, 1);
                    let k = e.constant(Constant::Type(struct_type_index));
                    e.wide(Op::StructNewDefault, d, k);
                }
                Operator::ArrayNew { array_type_index } => {
                    let base = at[h - 2];
                    let k = e.constant(Constant::Type(array_type_index));
                    e.op(Op::ArrayNew, k, 0, base);
                    at.truncate(h - 1);
                    push(&mut at, &mut e, 1);
                }
                Operator::ArrayNewDefault { array_type_index } => {
                    let x = at[h - 1];
                    let k = e.constant(Constant::Type(array_type_index));
                    e.op(Op::ArrayNewDefault, x, x, k);
                }
                Operator::ArrayNewFixed { array_type_index, array_size } => {
                    let n = array_size as usize;
                    let base = at[h - n];
                    let k = e.constant(Constant::Type(array_type_index));
                    e.op(Op::ArrayNewFixed, k, array_size, base);
                    at.truncate(h - n + 1);
                    push(&mut at, &mut e, 1);
                }
                other => return Err(WasmError::unsupported(pos, format!("constant expression {other:?}"))),
            }
        }
        let words = at[1] - at[0];
        e.op(Op::ReturnN, 0, 0, words);
        let f = WasmFunction { ty: u32::MAX, params: 0, results: 1, code: e.finish(0)?, handlers: alloc::boxed::Box::new([]) };
        self.module.inits.push(f);
        Ok(u32::try_from(self.module.inits.len() - 1).unwrap_or(0))
    }

    /// An initializer returning a reference to function `f`.
    pub(super) fn function_ref(&mut self, f: u32) -> Result<u32, WasmError> {
        let mut e = Emitter::new(1, false);
        e.wide(Op::RefFunc, 0, f);
        e.op(Op::ReturnN, 0, 0, 1);
        self.module.inits.push(WasmFunction { ty: u32::MAX, params: 0, results: 1, code: e.finish(0)?, handlers: alloc::boxed::Box::new([]) });
        Ok(u32::try_from(self.module.inits.len() - 1).unwrap_or(0))
    }
}
