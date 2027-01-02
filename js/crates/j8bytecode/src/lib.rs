extern crate alloc;
extern crate self as j8bytecode;

mod asm;
mod code;
mod function;
mod insn;
mod isa;
mod table;
mod v8;
mod wasm_module;

pub use asm::{Asm, AsmError};
pub use code::{Code, Deferred, Function, Kind, KindMap, Unit};
pub use function::{
    ArrayBoilerplate, CatchPrediction, ClassBoilerplate, ClassMember, Constant, Context, ContextVariable, ContinuationToken, DebugTable, EvalDeclaration, GlobalDeclaration, HandlerEntry,
    LiteralValue, LocalVariable, MemberKind, ObjectBoilerplate, ScopeInfo, SourcePosition, TemplateObject, VariableRole, WasmMemArg, atomic_shape,
};
pub use insn::{Arg, Ext, FeedbackKind, Fmt, Insn, InsnError, OpSpec};
pub use isa::Op;

/// The immediate operand of TestTypeOf, in its bytecode order.
pub const TYPE_TEST_NAMES: [&str; 8] = ["number", "string", "symbol", "boolean", "bigint", "undefined", "function", "object"];
pub use table::{Kept, Table, Text};
pub use v8::{Amid, FunctionKind, Intrinsic, NativeContextIndex, Runtime, ScopeType, VariableMode};
pub use wasm_module::{
    WasmCatch, WasmCatchKind, WasmCompositeType, WasmCustom, WasmData, WasmElement, WasmExport, WasmExternKind, WasmFieldType, WasmFuncType, WasmFunction, WasmGlobal, WasmGlobalType, WasmHandler,
    WasmHeapType, WasmImport, WasmImportKind, WasmLimits, WasmMemoryType, WasmModule, WasmRefType, WasmSegmentMode, WasmStorageType, WasmSubType, WasmTable, WasmTableType, WasmValType,
};
