//! The function a graph is built from: one bytecode, two compilers that write it.

use j8bytecode::{Constant, Insn};
use j8executor::JitFunction;
use j8framework::FuncId;

use crate::cfg::UseDef;
use crate::wasm::Wasm;

#[derive(Clone, Copy)]
pub enum Unit<'e> {
    Js(JitFunction<'e>),
    Wasm(&'e Wasm<'e>),
}

impl<'e> Unit<'e> {
    pub fn id(self) -> FuncId {
        match self {
            Unit::Js(f) => f.id(),
            Unit::Wasm(_) => FuncId(0),
        }
    }

    pub fn len(self) -> usize {
        match self {
            Unit::Js(f) => f.len(),
            Unit::Wasm(f) => f.len(),
        }
    }

    /// The registers of a frame, with those the builder adds.
    pub fn registers(self) -> usize {
        match self {
            Unit::Js(f) => f.registers(),
            Unit::Wasm(f) => f.registers(),
        }
    }

    pub fn insn(self, pc: usize) -> Insn {
        match self {
            Unit::Js(f) => f.insn(pc),
            Unit::Wasm(f) => f.insn(pc),
        }
    }

    pub fn constant(self, k: usize) -> Option<&'e Constant> {
        match self {
            Unit::Js(f) => f.constant(k),
            Unit::Wasm(f) => f.constant(k),
        }
    }

    pub fn has_handlers(self) -> bool {
        match self {
            Unit::Js(f) => f.has_handlers(),
            Unit::Wasm(_) => false,
        }
    }

    pub fn use_def(self, pc: usize) -> UseDef {
        match self {
            Unit::Js(f) => UseDef::js(f.insn(pc), f.registers()),
            Unit::Wasm(f) => f.use_def(pc),
        }
    }
}
