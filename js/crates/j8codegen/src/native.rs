//! Whole graphs to machine code through mliruno: their `llvm.func`s (`lower.rs`) are optimized, their instructions
//! selected and their registers allocated for the host, and each function is encoded on its own (`print_mc`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
mod a64;

use crate::codegen::Generated;
use crate::lower::{Host, Lower};
use j8ir::Graph;
use mliruno::context::Context;
use mliruno::format::dialects::builtin::BuiltinDialect;
use mliruno::format::dialects::func::{FuncDialect, FuncOp};
use mliruno::format::dialects::llvm::LlvmDialect;
use mliruno::format::{Dialect, Dialects, SsaCfg};
use mliruno::pass::{Canonicalize, CommonSubexpressionElimination, LoopHoist, P64, PassCx, PassManager};

/// Heads of innermost loops are aligned to a fetch block, unless that takes more padding than this.
const LOOP_ALIGN: usize = 16;
const LOOP_MAX_PAD: usize = 8;

/// The dialects, context and pipeline: built once, used for every function.
pub struct NativeBackend {
    dialects: Dialects,
    ctx: Context,
    pipeline: PassManager,
}

impl Default for NativeBackend {
    /// The host's backend.
    fn default() -> Self {
        let mut dialects = Dialects::new();
        let pipeline = PassManager::new().add(Canonicalize::new()).add(CommonSubexpressionElimination::new()).add(LoopHoist::<P64>::new()).add(Canonicalize::new());
        #[cfg(target_arch = "aarch64")]
        let pipeline = {
            dialects.add(mliruno::format::dialects::aarch64::Aarch64::default());
            let mut lower = mliruno::pass::LlvmToAarch64::new();
            a64::register(lower.rules_mut());
            pipeline.add(lower).add(mliruno::pass::Aarch64RegAlloc::new())
        };
        #[cfg(target_arch = "x86_64")]
        let pipeline = {
            dialects.add(<mliruno::format::dialects::x86::X86>::default());
            pipeline.add(mliruno::pass::LlvmToX86::new()).add(mliruno::pass::X86ExtElim::new()).add(mliruno::pass::X86RegAlloc::new())
        };
        let mut f = FuncDialect::default();
        f.register_op::<FuncOp>();
        dialects.add(f);
        dialects.add(BuiltinDialect::all());
        dialects.add(LlvmDialect::all());
        let mut ctx = Context::new();
        dialects.declare_traits(&mut ctx);
        Self { dialects, ctx, pipeline }
    }
}

impl NativeBackend {
    /// The machine code of each of a WebAssembly function's graphs.
    pub fn wasm(&self, graphs: &[Graph]) -> Result<Vec<Vec<u8>>, String> {
        let functions = graphs.iter().enumerate().map(|(i, g)| Lower::wasm(&format!("f{i}"), g)).collect::<Result<Vec<_>, _>>()?;
        self.compile(&functions.concat())
    }

    /// The machine code of a JavaScript function's graph, its exits and its helper calls.
    pub fn js(&self, g: &Graph, host: &Host<'_>) -> Result<Generated, String> {
        let (function, mut out) = Lower::js("js", g, host)?;
        out.bytes = self.compile(&function)?.pop().ok_or("no code")?;
        Ok(out)
    }

    /// The machine code of each `llvm.func` of `functions`.
    fn compile(&self, functions: &str) -> Result<Vec<Vec<u8>>, String> {
        let module = format!("module {{\n{functions}}}\n");
        self.assemble(&module).map_err(|e| format!("{e}\n{module}"))
    }

    fn assemble(&self, module: &str) -> Result<Vec<Vec<u8>>, String> {
        let exec = moremath::ThreadSingle;
        let mut ssa = self.dialects.parse(&self.ctx, module, &exec).map_err(|e| format!("parse: {e}"))?;
        self.pipeline.run(PassCx::new(&self.ctx, &self.dialects), &mut ssa, &exec).map_err(|e| format!("{e}"))?;
        let mut out = Vec::new();
        for (name, region) in Self::functions(&ssa) {
            let (bytes, fixups) = self.dialects.print_mc(&self.ctx, &ssa, region, LOOP_ALIGN, LOOP_MAX_PAD).map_err(|e| format!("@{name}: {e}"))?.into_parts();
            // Everything outside is called by address, so nothing is left to patch.
            if let Some(x) = fixups.first() {
                return Err(format!("@{name} refers to {:?}", x.target));
            }
            out.push(bytes);
        }
        Ok(out)
    }

    /// The bodies of the `func.func`s, at the top or in a `builtin.module`.
    fn functions(ssa: &SsaCfg<'_>) -> Vec<(String, mliruno::context::RegionId)> {
        let mut out = Vec::new();
        let mut blocks = alloc::vec![ssa.top()];
        while let Some(b) = blocks.pop() {
            for op in ssa.block(b).ops() {
                if let Some(f) = ssa.op(op).get::<FuncOp>() {
                    if let Some(&r) = ssa.op(op).regions().first()
                        && !ssa.region(r).blocks().is_empty()
                    {
                        out.push((String::from(&*f.sym_name), r));
                    }
                } else if ssa.op(op).name() == "builtin.module" {
                    for &r in ssa.op(op).regions() {
                        blocks.extend(ssa.region(r).blocks().iter().rev());
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::NativeBackend;

    #[test]
    fn a_loop_runs() {
        let b = NativeBackend::default();
        let m = r#"module {
  llvm.func @sum(%n: i64) -> i64 {
    %one = llvm.mlir.constant(1 : i64) : i64
    %s = llvm.alloca %one x i64 : (i64) -> !llvm.ptr
    %i = llvm.alloca %one x i64 : (i64) -> !llvm.ptr
    %z = llvm.mlir.constant(0 : i64) : i64
    llvm.store %z, %s : i64, !llvm.ptr
    llvm.store %z, %i : i64, !llvm.ptr
    llvm.br ^head
  ^head:
    %iv = llvm.load %i : !llvm.ptr -> i64
    %c = llvm.icmp "slt" %iv, %n : i64
    llvm.cond_br %c, ^body, ^done
  ^body:
    %sv = llvm.load %s : !llvm.ptr -> i64
    %sv2 = llvm.add %sv, %iv : i64
    llvm.store %sv2, %s : i64, !llvm.ptr
    %iv2 = llvm.add %iv, %one : i64
    llvm.store %iv2, %i : i64, !llvm.ptr
    llvm.br ^head
  ^done:
    %r = llvm.load %s : !llvm.ptr -> i64
    llvm.return %r : i64
  }
}
"#;
        let fs = b.assemble(m).unwrap_or_else(|e| panic!("{e}"));
        let f = &fs[0];
        let mut arena = crate::arena::Arena::default();
        let at = arena.place(f).expect("placed");
        let run: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(at) };
        assert_eq!(run(100), 4950);
    }
}
