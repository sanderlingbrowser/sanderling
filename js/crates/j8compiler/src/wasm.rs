use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use j8bytecode::{
    WasmCompositeType, WasmCustom, WasmData, WasmElement, WasmExport, WasmExternKind, WasmFieldType, WasmFuncType, WasmFunction, WasmGlobal, WasmGlobalType, WasmHeapType, WasmImport, WasmImportKind,
    WasmLimits, WasmMemoryType, WasmModule, WasmRefType, WasmSegmentMode, WasmStorageType, WasmSubType, WasmTable, WasmTableType, WasmValType,
};
use wasmparser::{
    AbstractHeapType, BinaryReaderError, CompositeInnerType, DataKind, ElementItems, ElementKind, ExternalKind, FuncToValidate, HeapType, MemoryType, Parser, Payload, RefType, StorageType, TableInit,
    TableType, TypeRef, ValType, ValidPayload, Validator, WasmFeatures,
};

use body::Body;

mod body;
mod emit;
mod init;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmErrorKind {
    Invalid,
    Unsupported,
}

#[derive(Clone, Debug)]
pub struct WasmError {
    pub kind: WasmErrorKind,
    pub message: Box<str>,
    pub offset: usize,
}

impl From<BinaryReaderError> for WasmError {
    fn from(e: BinaryReaderError) -> Self {
        Self { kind: WasmErrorKind::Invalid, message: e.message().into(), offset: usize::try_from(e.offset()).unwrap_or(usize::MAX) }
    }
}

impl WasmError {
    fn unsupported(offset: usize, what: impl Into<String>) -> Self {
        Self { kind: WasmErrorKind::Unsupported, message: what.into().into_boxed_str(), offset }
    }
}

impl core::fmt::Display for WasmError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?} at {:#x}: {}", self.kind, self.offset, self.message)
    }
}

trait Convert<T> {
    fn convert(self) -> T;
}

pub trait CompileWasm: Sized {
    fn compile_wasm(bytes: &[u8]) -> Result<Self, WasmError>;
}

impl Convert<WasmRefType> for RefType {
    fn convert(self) -> WasmRefType {
        let r = self;
        let heap = match r.heap_type() {
            HeapType::Concrete(i) | HeapType::Exact(i) => WasmHeapType::Concrete(i.as_module_index().unwrap_or(u32::MAX)),
            HeapType::Abstract { ty, .. } => match ty {
                AbstractHeapType::Func => WasmHeapType::Func,
                AbstractHeapType::Extern => WasmHeapType::Extern,
                AbstractHeapType::Any => WasmHeapType::Any,
                AbstractHeapType::Eq => WasmHeapType::Eq,
                AbstractHeapType::I31 => WasmHeapType::I31,
                AbstractHeapType::Struct => WasmHeapType::Struct,
                AbstractHeapType::Array => WasmHeapType::Array,
                AbstractHeapType::Exn => WasmHeapType::Exn,
                AbstractHeapType::NoFunc => WasmHeapType::NoFunc,
                AbstractHeapType::NoExtern => WasmHeapType::NoExtern,
                AbstractHeapType::NoExn => WasmHeapType::NoExn,
                _ => WasmHeapType::None,
            },
        };
        WasmRefType { nullable: r.is_nullable(), heap }
    }
}

impl Convert<WasmValType> for ValType {
    fn convert(self) -> WasmValType {
        match self {
            ValType::I32 => WasmValType::I32,
            ValType::I64 => WasmValType::I64,
            ValType::F32 => WasmValType::F32,
            ValType::F64 => WasmValType::F64,
            ValType::V128 => WasmValType::V128,
            ValType::Ref(r) => WasmValType::Ref(r.convert()),
        }
    }
}

impl Convert<WasmFuncType> for &wasmparser::FuncType {
    fn convert(self) -> WasmFuncType {
        let f = self;
        WasmFuncType { params: f.params().iter().map(|&t| t.convert()).collect(), results: f.results().iter().map(|&t| t.convert()).collect() }
    }
}

impl Convert<WasmFieldType> for wasmparser::FieldType {
    fn convert(self) -> WasmFieldType {
        let storage = match self.element_type {
            StorageType::I8 => WasmStorageType::I8,
            StorageType::I16 => WasmStorageType::I16,
            StorageType::Val(v) => WasmStorageType::Val(v.convert()),
        };
        WasmFieldType { storage, mutable: self.mutable }
    }
}

impl Convert<WasmSubType> for &wasmparser::SubType {
    fn convert(self) -> WasmSubType {
        let composite = match &self.composite_type.inner {
            CompositeInnerType::Func(f) => WasmCompositeType::Func(f.convert()),
            CompositeInnerType::Struct(st) => WasmCompositeType::Struct(st.fields.iter().map(|f| f.convert()).collect()),
            CompositeInnerType::Array(a) => WasmCompositeType::Array(a.0.convert()),
            CompositeInnerType::Cont(_) => WasmCompositeType::Struct(Box::new([])),
        };
        WasmSubType { is_final: self.is_final, supertype: self.supertype_idxs.first().and_then(wasmparser::PackedIndex::as_module_index), composite }
    }
}

impl Convert<WasmTableType> for TableType {
    fn convert(self) -> WasmTableType {
        let t = self;
        WasmTableType { element: t.element_type.convert(), limits: WasmLimits { min: t.initial, max: t.maximum }, table64: t.table64 }
    }
}

impl Convert<WasmMemoryType> for MemoryType {
    fn convert(self) -> WasmMemoryType {
        let m = self;
        WasmMemoryType { limits: WasmLimits { min: m.initial, max: m.maximum }, memory64: m.memory64, shared: m.shared, page_size_log2: u8::try_from(m.page_size_log2()).unwrap_or(16) }
    }
}

impl Convert<WasmGlobalType> for wasmparser::GlobalType {
    fn convert(self) -> WasmGlobalType {
        let g = self;
        WasmGlobalType { content: g.content_type.convert(), mutable: g.mutable }
    }
}

impl Convert<WasmExternKind> for ExternalKind {
    fn convert(self) -> WasmExternKind {
        match self {
            ExternalKind::Func | ExternalKind::FuncExact => WasmExternKind::Func,
            ExternalKind::Table => WasmExternKind::Table,
            ExternalKind::Memory => WasmExternKind::Memory,
            ExternalKind::Global => WasmExternKind::Global,
            ExternalKind::Tag => WasmExternKind::Tag,
        }
    }
}

struct Leb;

impl Leb {
    fn u64(b: &[u8]) -> (u64, usize) {
        let mut v = 0u64;
        for (i, &x) in b.iter().enumerate().take(10) {
            v |= u64::from(x & 0x7f) << (7 * i);
            if x & 0x80 == 0 {
                return (v, i + 1);
            }
        }
        (v, b.len().min(10))
    }
}

struct ModuleBuilder<'m> {
    bytes: &'m [u8],
    module: WasmModule,
    functions: Vec<u32>,
}

impl ModuleBuilder<'_> {
    #[expect(clippy::too_many_lines, reason = "one arm per module section")]
    fn payload(&mut self, validator: &mut Validator, payload: Payload<'_>) -> Result<(), WasmError> {
        if let ValidPayload::Func(func, body) = validator.payload(&payload)? {
            let index = u32::try_from(self.module.functions.len()).unwrap_or(0);
            let ty = self.functions.get(index as usize).copied().unwrap_or(0);
            let sig = self.module.func_type(ty);
            let (params, results) = (u32::try_from(sig.params.len()).unwrap_or(0), u32::try_from(sig.results.len()).unwrap_or(0));
            let validator =
                || FuncToValidate { resources: func.resources.clone(), index: func.index, ty: func.ty, features: func.features }.into_validator(wasmparser::FuncValidatorAllocations::default());
            let f = match Body::new(self.bytes, validator(), body.clone()).compile(ty, params, results, false) {
                Err(e) if Body::too_long(&e) => Body::new(self.bytes, validator(), body).compile(ty, params, results, true)?,
                r => r?,
            };
            self.module.functions.push(f);
            return Ok(());
        }
        match payload {
            Payload::TypeSection(r) => {
                for group in r {
                    let mut n = 0u32;
                    for (_, sub) in group?.into_types_and_offsets() {
                        self.module.types.push(sub.convert());
                        n += 1;
                    }
                    self.module.groups.push(n);
                }
            }
            Payload::ImportSection(r) => {
                for imp in r.into_imports() {
                    let imp = imp?;
                    let kind = match imp.ty {
                        TypeRef::Func(t) | TypeRef::FuncExact(t) => WasmImportKind::Func(t),
                        TypeRef::Table(t) => WasmImportKind::Table(t.convert()),
                        TypeRef::Memory(m) => WasmImportKind::Memory(m.convert()),
                        TypeRef::Global(g) => WasmImportKind::Global(g.convert()),
                        TypeRef::Tag(t) => WasmImportKind::Tag(t.func_type_idx),
                    };
                    if let WasmImportKind::Func(t) = kind {
                        self.functions.push(t);
                        self.module.functions.push(WasmFunction { ty: t, ..WasmFunction::default() });
                    }
                    self.module.imports.push(WasmImport { module: imp.module.into(), name: imp.name.into(), kind });
                }
            }
            Payload::FunctionSection(r) => {
                for t in r {
                    self.functions.push(t?);
                }
            }
            Payload::TableSection(r) => {
                for t in r {
                    let t = t?;
                    let init = match t.init {
                        TableInit::RefNull => None,
                        TableInit::Expr(e) => Some(self.init(&e)?),
                    };
                    self.module.tables.push(WasmTable { ty: t.ty.convert(), init });
                }
            }
            Payload::MemorySection(r) => {
                for m in r {
                    self.module.memories.push(m?.convert());
                }
            }
            Payload::TagSection(r) => {
                for t in r {
                    self.module.tags.push(t?.func_type_idx);
                }
            }
            Payload::GlobalSection(r) => {
                for g in r {
                    let g = g?;
                    let init = self.init(&g.init_expr)?;
                    self.module.globals.push(WasmGlobal { ty: g.ty.convert(), init });
                }
            }
            Payload::ExportSection(r) => {
                for x in r {
                    let x = x?;
                    self.module.exports.push(WasmExport { name: x.name.into(), kind: x.kind.convert(), index: x.index });
                }
            }
            Payload::StartSection { func, .. } => self.module.start = Some(func),
            Payload::CustomSection(c) => self.module.customs.push(WasmCustom { name: c.name().into(), bytes: c.data().into() }),
            Payload::ElementSection(r) => {
                for el in r {
                    let el = el?;
                    let mode = match el.kind {
                        ElementKind::Passive => WasmSegmentMode::Passive,
                        ElementKind::Declared => WasmSegmentMode::Declared,
                        ElementKind::Active { table_index, offset_expr } => WasmSegmentMode::Active { index: table_index.unwrap_or(0), offset: self.init(&offset_expr)? },
                    };
                    let (element, items) = match el.items {
                        ElementItems::Functions(fs) => {
                            let mut items = Vec::new();
                            for f in fs {
                                items.push(self.function_ref(f?)?);
                            }
                            (WasmRefType { nullable: false, heap: WasmHeapType::Func }, items)
                        }
                        ElementItems::Expressions(t, es) => {
                            let mut items = Vec::new();
                            for x in es {
                                items.push(self.init(&x?)?);
                            }
                            (t.convert(), items)
                        }
                    };
                    self.module.elements.push(WasmElement { mode, element, items: items.into() });
                }
            }
            Payload::DataSection(r) => {
                for d in r {
                    let d = d?;
                    let mode = match d.kind {
                        DataKind::Passive => WasmSegmentMode::Passive,
                        DataKind::Active { memory_index, offset_expr } => WasmSegmentMode::Active { index: memory_index, offset: self.init(&offset_expr)? },
                    };
                    self.module.data.push(WasmData { mode, bytes: d.data.into() });
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl CompileWasm for WasmModule {
    fn compile_wasm(bytes: &[u8]) -> Result<Self, WasmError> {
        let mut validator = Validator::new_with_features(WasmFeatures::WASM3);
        let mut b = ModuleBuilder { bytes, module: WasmModule::default(), functions: Vec::new() };
        for payload in Parser::new(0).parse_all(bytes) {
            b.payload(&mut validator, payload?)?;
        }
        Ok(b.module)
    }
}
