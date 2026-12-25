use alloc::sync::{Arc, Weak};
use std::sync::{Mutex, PoisonError};
use alloc::vec;
use alloc::vec::Vec;

mod entity;
mod gc;
mod jit;
mod js;
mod simd;
mod types;

pub use entity::{
    CellsBrand, FuncBrand, GlobalBrand, InstanceBrand, MemoryBrand, TableBrand, TagBrand, TypesBrand, WasmCells, WasmCompiled, WasmFunc, WasmGlobal, WasmInstance, WasmMemory, WasmTable, WasmTag,
    WasmTypes,
};
use entity::{Code, Ptr};
use gc::{Objects, WasmObject, Word};
use j8bytecode::{
    Constant, Insn, Op, WasmCatchKind, WasmCompositeType, WasmExternKind, WasmFuncType, WasmGlobalType, WasmImportKind, WasmMemArg, WasmMemoryType, WasmRefType, WasmSegmentMode, WasmStorageType,
    WasmTableType, WasmValType,
};
use j8framework::{ExternalCharge, GcSlot, IsoCell, Mutation, ScopeLocal, Static, Termination, WordSlot};
use j8lockfree::AtomicRefCell;
use jit::WasmJit;
pub use jit::{WasmCtx, WasmJitFunction, WasmMachine, WasmMemoryOwner};
pub use js::WebAssembly;
use types::{Hierarchy, Layout, Types};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTrap {
    Unreachable,
    IntegerDivideByZero,
    IntegerOverflow,
    InvalidConversion,
    OutOfBoundsMemory,
    OutOfBoundsTable,
    UndefinedElement,
    UninitializedElement,
    IndirectCallTypeMismatch,
    NullReference,
    CallStackExhausted,
    NullStructure,
    NullArray,
    NullI31,
    CastFailure,
    OutOfBoundsArray,
    ArrayTooLarge,
    Exception,
    Unsupported,
    /// The agent is being terminated: no handler catches it.
    Terminated,
}

impl WasmTrap {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::IntegerDivideByZero => "integer divide by zero",
            Self::IntegerOverflow => "integer overflow",
            Self::InvalidConversion => "invalid conversion to integer",
            Self::OutOfBoundsMemory => "out of bounds memory access",
            Self::OutOfBoundsTable => "out of bounds table access",
            Self::UndefinedElement => "undefined element",
            Self::UninitializedElement => "uninitialized element",
            Self::IndirectCallTypeMismatch => "indirect call type mismatch",
            Self::NullReference => "null reference",
            Self::CallStackExhausted => "call stack exhausted",
            Self::NullStructure => "null structure reference",
            Self::NullArray => "null array reference",
            Self::NullI31 => "null i31 reference",
            Self::CastFailure => "cast failure",
            Self::OutOfBoundsArray => "out of bounds array access",
            Self::ArrayTooLarge => "requested new array is too large",
            Self::Exception => "uncaught exception",
            Self::Unsupported => "unsupported",
            Self::Terminated => "terminated",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmThrow {
    Trap(WasmTrap),
    Exception(u64),
}

impl From<WasmTrap> for WasmThrow {
    fn from(t: WasmTrap) -> Self {
        Self::Trap(t)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmRef {
    Null,
    Func,
    Host(u32),
    I31(i32),
    Struct,
    Array,
    Exn,
    Js(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128(u128),
    Ref(WasmRef),
}

impl WasmValue {
    pub fn vector(self) -> u128 {
        if let Self::V128(v) = self { v } else { 0 }
    }

    pub fn slot(self) -> u64 {
        match self {
            Self::I32(v) => u64::from(v.cast_unsigned()),
            Self::I64(v) => v.cast_unsigned(),
            Self::F32(v) => u64::from(v),
            Self::F64(v) => v,
            Self::V128(v) => u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0),
            Self::Ref(r) => u64::from(match r {
                WasmRef::Host(n) => Word::Host(n),
                WasmRef::I31(v) => Word::I31(v),
                WasmRef::Js(w) => Word::Js(w),
                _ => Word::Null,
            }),
        }
    }

    pub fn words(self) -> (u64, u128) {
        (self.slot(), self.vector())
    }
}

#[derive(Clone, Copy)]
struct Slot(u64);

impl Slot {
    fn u32(self) -> u32 {
        u32::try_from(self.0 & u64::from(u32::MAX)).unwrap_or(0)
    }

    fn i32(self) -> i32 {
        self.u32().cast_signed()
    }

    fn f32(self) -> f32 {
        f32::from_bits(self.u32())
    }

    fn f64(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Clone, Copy)]
pub enum WasmExtern<'scope> {
    Func(ScopeLocal<'scope, WasmFunc<'scope>>),
    Table(ScopeLocal<'scope, WasmTable<'scope>>),
    Memory(ScopeLocal<'scope, WasmMemory<'scope>>),
    Global(ScopeLocal<'scope, WasmGlobal<'scope>>),
    Tag(ScopeLocal<'scope, WasmTag<'scope>>),
}

impl From<WasmExtern<'_>> for WasmExternKind {
    fn from(e: WasmExtern<'_>) -> Self {
        match e {
            WasmExtern::Func(_) => Self::Func,
            WasmExtern::Table(_) => Self::Table,
            WasmExtern::Memory(_) => Self::Memory,
            WasmExtern::Global(_) => Self::Global,
            WasmExtern::Tag(_) => Self::Tag,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmLinkError {
    IncompatibleImport,
    MissingImport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmInstantiateError {
    Link(WasmLinkError),
    Trap(WasmThrow),
    /// No memory for a memory the module defines: the host refused its bytes, or the system had none.
    Memory,
}

impl From<WasmThrow> for WasmInstantiateError {
    fn from(t: WasmThrow) -> Self {
        Self::Trap(t)
    }
}

impl From<WasmTrap> for WasmInstantiateError {
    fn from(t: WasmTrap) -> Self {
        Self::Trap(WasmThrow::Trap(t))
    }
}

pub trait WasmHost<'scope> {
    fn call(&mut self, mc: &Mutation<'scope>, func: &'scope WasmFunc<'scope>, ty: &WasmFuncType, args: &[(u64, u128)]) -> Result<Vec<(u64, u128)>, WasmThrow>;

    /// `WasmStore::with_stop`'s flag asks running code to stop: serve what waits; an error ends the code.
    fn halted(&mut self) -> Result<(), WasmThrow> {
        Ok(())
    }

    /// Pay for `n` instructions that ran.
    fn spent(&mut self, _n: usize) {}

    /// Count `bytes` a linear memory is about to take in the heap's use, or refuse them (None) when the host's heap limit has no room for them.
    fn charge(&mut self, mc: &Mutation<'scope>, bytes: usize) -> Option<ExternalCharge> {
        Some(mc.gc_scope().charge_external(bytes))
    }
}

struct Activation<'scope> {
    instance: &'scope WasmInstance<'scope>,
    code: Arc<Code>,
    fp: usize,
    pc: usize,
}

const MAX_DEPTH: usize = 50_000;

/// Words that the registers of all functions running may take: 64 MB.
const MOST_STACK: usize = 8 << 20;
const MAX_PAGES: u64 = 65_536;
const MAX_TABLE: u64 = 10_000_000;

impl WasmTypes {
    pub fn alloc<'scope>(mc: &Mutation<'scope>) -> ScopeLocal<'scope, Self> {
        /// The types of every isolate, by its number: an id must mean the same in all realms of one, as functions, tables and objects go from one to the other.
        static ALL: Mutex<Vec<(u64, Weak<AtomicRefCell<Types>>)>> = Mutex::new(Vec::new());
        let isolate = mc.isolate();
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, types)| types.strong_count() > 0);
        let types = all.iter().find(|(i, _)| *i == isolate).and_then(|(_, types)| types.upgrade()).unwrap_or_else(|| {
            let types = Arc::new(AtomicRefCell::new(Types::default()));
            all.push((isolate, Arc::downgrade(&types)));
            types
        });
        drop(all);
        mc.alloc(Self(Static(types)))
    }
}

pub struct WasmStore<'a, 'scope> {
    mc: &'a Mutation<'scope>,
    types: &'scope WasmTypes,
    host: &'a mut dyn WasmHost<'scope>,
    /// The registers of every frame: a `v128` takes two.
    stack: Vec<u64>,
    thrown: u64,
    /// The JIT hot functions go to, if any.
    tier: Option<&'a dyn crate::Tier>,
    /// What other threads stop running code by.
    stop: Option<&'a Termination>,
    ctx: alloc::boxed::Box<WasmCtx<'a, 'scope>>,
}

impl<'a, 'scope> WasmStore<'a, 'scope> {
    pub fn new(mc: &'a Mutation<'scope>, types: ScopeLocal<'scope, WasmTypes>, host: &'a mut dyn WasmHost<'scope>) -> Self {
        Self { mc, types: types.get(), host, stack: Vec::new(), thrown: 0, tier: None, stop: None, ctx: Self::new_ctx() }
    }

    /// Has code look at `stop` every `WasmCtx::CHUNK` instructions, at a call or a back edge (see `WasmHost::halted`).
    #[must_use]
    pub fn with_stop(mut self, stop: &'a Termination) -> Self {
        self.stop = Some(stop);
        self
    }

    /// Stops for a termination or an interrupt when one waits.
    #[inline]
    fn poll(&mut self) -> Result<(), WasmTrap> {
        if self.ctx.is_spent() { self.spent() } else { Ok(()) }
    }

    /// Has the host pay for what ran since the last time.
    fn settle(&mut self) {
        let n = self.ctx.take_used();
        self.host.spent(n);
    }

    #[cold]
    fn spent(&mut self) -> Result<(), WasmTrap> {
        self.settle();
        if !self.stop.is_some_and(Termination::halts) {
            return Ok(());
        }
        self.host.halted().map_err(|t| self.fault(t))
    }

    /// The trap that unwinds for what a host threw.
    fn fault(&mut self, t: WasmThrow) -> WasmTrap {
        match t {
            WasmThrow::Trap(t) => t,
            WasmThrow::Exception(w) => {
                self.thrown = w;
                WasmTrap::Exception
            }
        }
    }

    fn registry(&self) -> j8lockfree::AtomicRef<'_, Types> {
        self.types.0.borrow()
    }

    pub fn func_type_id(&self, ty: &WasmFuncType) -> u32 {
        self.types.0.borrow_mut().func(ty)
    }

    pub fn func_type(&self, f: &WasmFunc<'_>) -> WasmFuncType {
        self.registry().get(f.canon).sub.func().cloned().unwrap_or_default()
    }

    pub fn host_func(&self, ty: &WasmFuncType, host: u64) -> ScopeLocal<'scope, WasmFunc<'scope>> {
        let canon = self.func_type_id(ty);
        self.mc.alloc(WasmFunc { canon, index: 0, instance: GcSlot::default(), host: WordSlot::new(host), js: WordSlot::new(0) })
    }

    pub fn host_table(&self, ty: WasmTableType, init: u64) -> ScopeLocal<'scope, WasmTable<'scope>> {
        let n = usize::try_from(ty.limits.min).unwrap_or(0);
        let cells = WasmCells::alloc(self.mc, core::iter::repeat_n(init, n));
        self.mc.alloc(WasmTable { ty: Static(ty), cells: GcSlot::from(cells), js: WordSlot::new(0) })
    }

    /// A memory of type `ty`, or None when the host refuses its bytes or there is no memory for them.
    pub fn host_memory(&mut self, ty: WasmMemoryType) -> Option<ScopeLocal<'scope, WasmMemory<'scope>>> {
        let charge = self.host.charge(self.mc, WasmMemory::initial_bytes(ty)?)?;
        Some(self.mc.alloc(WasmMemory::new(ty, charge)?))
    }

    pub fn host_global(&self, ty: WasmGlobalType, v: (u64, u128)) -> ScopeLocal<'scope, WasmGlobal<'scope>> {
        self.mc.alloc(WasmGlobal::new(ty, v))
    }

    pub fn host_tag(&self, ty: &WasmFuncType) -> ScopeLocal<'scope, WasmTag<'scope>> {
        let canon = self.func_type_id(ty);
        self.mc.alloc(WasmTag { canon, js: WordSlot::new(0) })
    }

    pub fn export(instance: &WasmInstance<'scope>, name: &str) -> Option<WasmExtern<'scope>> {
        let e = instance.module.module.export(name)?;
        let i = e.index as usize;
        Some(match e.kind {
            WasmExternKind::Func => WasmExtern::Func(instance.funcs[i].get()?),
            WasmExternKind::Table => WasmExtern::Table(instance.tables[i].get()?),
            WasmExternKind::Memory => WasmExtern::Memory(instance.memories[i].get()?),
            WasmExternKind::Global => WasmExtern::Global(instance.globals[i].get()?),
            WasmExternKind::Tag => WasmExtern::Tag(instance.tags[i].get()?),
        })
    }

    pub fn value(&self, ty: WasmValType, (s, v): (u64, u128)) -> WasmValue {
        match ty {
            WasmValType::I32 => WasmValue::I32(Slot(s).i32()),
            WasmValType::I64 => WasmValue::I64(s.cast_signed()),
            WasmValType::F32 => WasmValue::F32(Slot(s).u32()),
            WasmValType::F64 => WasmValue::F64(s),
            WasmValType::V128 => WasmValue::V128(v),
            WasmValType::Ref(t) => {
                let h = self.registry().hierarchy(t.heap);
                WasmValue::Ref(match Word::decode(s, h) {
                    Word::Null => WasmRef::Null,
                    Word::Func(_) => WasmRef::Func,
                    Word::Host(n) => WasmRef::Host(n),
                    Word::I31(v) => WasmRef::I31(v),
                    Word::Js(w) => WasmRef::Js(w),
                    Word::Object(_) if h == Hierarchy::Exn => WasmRef::Exn,
                    Word::Object(w) => match self.composite(w) {
                        Some(true) => WasmRef::Array,
                        _ => WasmRef::Struct,
                    },
                })
            }
        }
    }

    fn composite(&self, w: u64) -> Option<bool> {
        let o = WasmObject::get(w).filter(|o| !o.is_box())?;
        Some(matches!(self.registry().get(o.head()).sub.composite, WasmCompositeType::Array(_)))
    }

    pub fn hierarchy(&self, h: j8bytecode::WasmHeapType) -> Hierarchy {
        self.registry().hierarchy(h)
    }

    fn limits_match(have: (u64, Option<u64>), want: (u64, Option<u64>)) -> bool {
        have.0 >= want.0
            && match (have.1, want.1) {
                (_, None) => true,
                (Some(h), Some(w)) => h <= w,
                (None, Some(_)) => false,
            }
    }

    fn link(&self, kind: &WasmImportKind, ext: WasmExtern<'scope>, ids: &[u32]) -> Result<(), WasmLinkError> {
        let canon = |i: u32| ids[i as usize];
        let types = self.registry();
        let ok = match (kind, ext) {
            (WasmImportKind::Func(t), WasmExtern::Func(f)) => types.sub(f.get().canon, canon(*t)),
            (WasmImportKind::Table(t), WasmExtern::Table(x)) => {
                let have = x.get();
                let size = u64::try_from(have.cells().len()).unwrap_or(0);
                WasmValType::Ref(have.ty.element) == WasmValType::Ref(t.element).map(&canon)
                    && have.ty.table64 == t.table64
                    && Self::limits_match((size, have.ty.limits.max), (t.limits.min, t.limits.max))
            }
            (WasmImportKind::Memory(t), WasmExtern::Memory(x)) => {
                let have = x.get();
                have.ty.memory64 == t.memory64 && have.ty.page_size_log2 == t.page_size_log2 && Self::limits_match((have.pages(), have.ty.limits.max), (t.limits.min, t.limits.max))
            }
            (WasmImportKind::Global(t), WasmExtern::Global(g)) => {
                let have = *g.get().ty;
                let want = t.content.map(&canon);
                have.mutable == t.mutable && if t.mutable { have.content == want } else { types.val_sub(have.content, want) }
            }
            (WasmImportKind::Tag(t), WasmExtern::Tag(x)) => x.get().canon == canon(*t),
            _ => false,
        };
        if ok { Ok(()) } else { Err(WasmLinkError::IncompatibleImport) }
    }

    pub fn instantiate(&mut self, compiled: &Arc<WasmCompiled>, imports: &[WasmExtern<'scope>]) -> Result<ScopeLocal<'scope, WasmInstance<'scope>>, WasmInstantiateError> {
        let module = &compiled.module;
        if imports.len() != module.imports.len() {
            return Err(WasmInstantiateError::Link(WasmLinkError::MissingImport));
        }
        let ids = self.types.0.borrow_mut().canonicalize(module);
        for (imp, &ext) in module.imports.iter().zip(imports) {
            self.link(&imp.kind, ext, &ids).map_err(WasmInstantiateError::Link)?;
        }
        let canon = |i: u32| ids[i as usize];
        let count = |k: WasmExternKind, defined: usize| module.imported(k).count() + defined;
        let (mut funcs, mut tables, mut memories, mut globals, mut tags) = (
            Self::slots(module.functions.len()),
            Self::slots(count(WasmExternKind::Table, module.tables.len())),
            Self::slots(count(WasmExternKind::Memory, module.memories.len())),
            Self::slots(count(WasmExternKind::Global, module.globals.len())),
            Self::slots(count(WasmExternKind::Tag, module.tags.len())),
        );
        let mut at = [0usize; 5];
        for &ext in imports {
            match ext {
                WasmExtern::Func(f) => (funcs[at[0]], at[0]) = (GcSlot::from(f), at[0] + 1),
                WasmExtern::Table(t) => (tables[at[1]], at[1]) = (GcSlot::from(t), at[1] + 1),
                WasmExtern::Memory(m) => (memories[at[2]], at[2]) = (GcSlot::from(m), at[2] + 1),
                WasmExtern::Global(g) => (globals[at[3]], at[3]) = (GcSlot::from(g), at[3] + 1),
                WasmExtern::Tag(t) => (tags[at[4]], at[4]) = (GcSlot::from(t), at[4] + 1),
            }
        }
        for (i, m) in module.memories.iter().enumerate() {
            memories[at[2] + i] = GcSlot::from(self.host_memory(*m).ok_or(WasmInstantiateError::Memory)?);
        }
        for (i, &t) in module.tags.iter().enumerate() {
            tags[at[4] + i] = GcSlot::from(self.mc.alloc(WasmTag { canon: canon(t), js: WordSlot::new(0) }));
        }
        let mc = self.mc;
        let inst = mc.alloc(WasmInstance {
            module: Static(compiled.clone()),
            types: Static(ids.clone().into()),
            funcs: funcs.into(),
            tables: tables.into(),
            memories: memories.into(),
            globals: globals.into(),
            tags: tags.into(),
            elems: Self::slots(module.elements.len()).into(),
            data: module.data.iter().map(|_| IsoCell::new(false)).collect(),
            js: WordSlot::new(0),
        });
        let instance = inst.get();
        for (i, f) in module.functions.iter().enumerate().skip(at[0]) {
            let func = mc.alloc(WasmFunc { canon: canon(f.ty), index: u32::try_from(i).unwrap_or(0), instance: GcSlot::from(inst), host: WordSlot::new(0), js: WordSlot::new(0) });
            instance.funcs[i].set(mc.gc_scope(), Some(func));
        }
        for (i, g) in module.globals.iter().enumerate() {
            let v = self.eval(instance, g.init)?;
            let ty = WasmGlobalType { content: g.ty.content.map(&canon), mutable: g.ty.mutable };
            instance.globals[at[3] + i].set(mc.gc_scope(), Some(self.host_global(ty, v)));
        }
        for (i, t) in module.tables.iter().enumerate() {
            let init = match t.init {
                Some(x) => self.eval(instance, x)?.0,
                None => 0,
            };
            let element = match WasmValType::Ref(t.ty.element).map(&canon) {
                WasmValType::Ref(r) => r,
                _ => t.ty.element,
            };
            instance.tables[at[1] + i].set(mc.gc_scope(), Some(self.host_table(WasmTableType { element, ..t.ty }, init)));
        }
        for (i, el) in module.elements.iter().enumerate() {
            let mut items = Vec::with_capacity(el.items.len());
            for &x in &el.items {
                items.push(self.eval(instance, x)?.0);
            }
            instance.elems[i].set(mc.gc_scope(), Some(WasmCells::alloc(mc, items)));
        }
        for (i, el) in module.elements.iter().enumerate() {
            match el.mode {
                WasmSegmentMode::Active { index, offset } => {
                    let at = self.eval(instance, offset)?.0;
                    let n = u64::try_from(el.items.len()).unwrap_or(0);
                    Self::table_init(mc, instance, index, u32::try_from(i).unwrap_or(0), at, 0, n)?;
                    instance.elems[i].set(mc.gc_scope(), None);
                }
                WasmSegmentMode::Declared => instance.elems[i].set(mc.gc_scope(), None),
                WasmSegmentMode::Passive => {}
            }
        }
        for (i, d) in module.data.iter().enumerate() {
            if let WasmSegmentMode::Active { index, offset } = d.mode {
                let at = self.eval(instance, offset)?.0;
                let n = u64::try_from(d.bytes.len()).unwrap_or(0);
                Self::memory_init(instance, index, u32::try_from(i).unwrap_or(0), at, 0, n)?;
                instance.data[i].set(true);
            }
        }
        if let Some(s) = module.start {
            let f = instance.funcs[s as usize].get().ok_or(WasmTrap::Unsupported)?;
            self.invoke(f, &[])?;
        }
        Ok(inst)
    }

    fn slots<T>(n: usize) -> Vec<GcSlot<'scope, T>> {
        (0..n).map(|_| GcSlot::default()).collect()
    }

    fn eval(&mut self, instance: &'scope WasmInstance<'scope>, init: u32) -> Result<(u64, u128), WasmThrow> {
        let fp = self.stack.len();
        let code = instance.module.init(init);
        let frame = self.frame(instance, code, fp);
        self.reserve(fp + 2);
        let r = self.call(frame);
        let (lo, hi) = (self.stack[fp], self.stack[fp + 1]);
        self.truncate(fp);
        let thrown = core::mem::take(&mut self.thrown);
        r.map_err(|t| if t == WasmTrap::Exception { WasmThrow::Exception(thrown) } else { WasmThrow::Trap(t) })?;
        Ok((lo, u128::from(lo) | (u128::from(hi) << u64::BITS)))
    }

    fn truncate(&mut self, n: usize) {
        self.stack.truncate(n);
    }

    fn reserve(&mut self, n: usize) {
        if self.stack.len() < n {
            self.stack.resize(n, 0);
        }
    }

    fn copy(&mut self, from: usize, to: usize, n: usize) {
        self.stack.copy_within(from..from + n, to);
    }

    /// Writes `v` of type `ty` at `at`; returns its width.
    fn put(&mut self, at: usize, ty: WasmValType, (s, v): (u64, u128)) -> usize {
        if ty == WasmValType::V128 {
            self.reserve(at + 2);
            self.stack[at] = u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0);
            self.stack[at + 1] = u64::try_from(v >> u64::BITS).unwrap_or(0);
            2
        } else {
            self.reserve(at + 1);
            self.stack[at] = s;
            1
        }
    }

    /// The value of type `ty` at `at`, and its width.
    fn take(&self, at: usize, ty: WasmValType) -> ((u64, u128), usize) {
        let lo = self.stack.get(at).copied().unwrap_or(0);
        if ty == WasmValType::V128 {
            let hi = self.stack.get(at + 1).copied().unwrap_or(0);
            ((lo, u128::from(lo) | (u128::from(hi) << u64::BITS)), 2)
        } else {
            ((lo, 0), 1)
        }
    }

    fn words(types: &[WasmValType]) -> usize {
        types.iter().map(|&t| if t == WasmValType::V128 { 2 } else { 1 }).sum()
    }

    pub fn invoke(&mut self, func: ScopeLocal<'scope, WasmFunc<'scope>>, args: &[(u64, u128)]) -> Result<Vec<(u64, u128)>, WasmThrow> {
        let ty = self.func_type(func.get());
        let fp = self.stack.len();
        let mut at = fp;
        for (&t, &a) in ty.params.iter().zip(args) {
            at += self.put(at, t, a);
        }
        self.reserve(fp + Self::words(&ty.results));
        let r = self.enter(func.get(), fp);
        self.settle();
        let out = r.map(|()| {
            let mut at = fp;
            ty.results
                .iter()
                .map(|&t| {
                    let (v, w) = self.take(at, t);
                    at += w;
                    v
                })
                .collect()
        });
        self.truncate(fp);
        let thrown = core::mem::take(&mut self.thrown);
        out.map_err(|t| if t == WasmTrap::Exception { WasmThrow::Exception(thrown) } else { WasmThrow::Trap(t) })
    }

    fn enter(&mut self, func: &'scope WasmFunc<'scope>, fp: usize) -> Result<(), WasmTrap> {
        self.poll()?;
        match func.instance.get() {
            Some(inst) => {
                let instance = inst.get();
                let code = instance.module.code(func.index);
                if let Some(m) = WasmJit::jitted(self, &code) {
                    return WasmJit::machine(self, m.call, instance, &code, fp);
                }
                let frame = self.frame(instance, code, fp);
                self.call(frame)
            }
            None => self.host(func, fp),
        }
    }

    fn host(&mut self, func: &'scope WasmFunc<'scope>, fp: usize) -> Result<(), WasmTrap> {
        let ty = self.func_type(func);
        let mut at = fp;
        let args: Vec<(u64, u128)> = ty
            .params
            .iter()
            .map(|&t| {
                let (v, w) = self.take(at, t);
                at += w;
                v
            })
            .collect();
        self.settle();
        let results = self.host.call(self.mc, func, &ty, &args).map_err(|t| self.fault(t))?;
        if self.stop.is_some_and(Termination::halts) {
            self.ctx.poll_soon();
        }
        let mut at = fp;
        for (&t, v) in ty.results.iter().zip(results) {
            at += self.put(at, t, v);
        }
        Ok(())
    }

    fn frame(&mut self, instance: &'scope WasmInstance<'scope>, code: Arc<Code>, fp: usize) -> Activation<'scope> {
        let end = fp + code.registers as usize;
        self.reserve(end);
        let params = fp + usize::from(code.code.params);
        if params < end {
            self.stack[params..end].fill(0);
        }
        Activation { instance, code, fp, pc: 0 }
    }

    fn table_init(mc: &Mutation<'scope>, instance: &'scope WasmInstance<'scope>, table: u32, elem: u32, d: u64, s: u64, n: u64) -> Result<(), WasmTrap> {
        let items = instance.elem(elem as usize);
        let cells = instance.table(table as usize).cells();
        let (d, s, n) = (usize::try_from(d).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
        if s.checked_add(n).is_none_or(|e| e > items.len()) || d.checked_add(n).is_none_or(|e| e > cells.len()) {
            return Err(WasmTrap::OutOfBoundsTable);
        }
        for (c, i) in cells[d..d + n].iter().zip(&items[s..s + n]) {
            c.set(mc.gc_scope(), i.get());
        }
        Ok(())
    }

    fn memory_init(instance: &WasmInstance<'_>, memory: u32, data: u32, d: u64, s: u64, n: u64) -> Result<(), WasmTrap> {
        let m = instance.memory(memory as usize);
        let bytes = instance.data(data as usize);
        let (s, n) = (usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
        let d = usize::try_from(m.index(d)).unwrap_or(usize::MAX);
        let mem = m.data();
        if s.checked_add(n).is_none_or(|e| e > bytes.len()) || d.checked_add(n).is_none_or(|e| e > mem.len()) {
            return Err(WasmTrap::OutOfBoundsMemory);
        }
        mem[d..d + n].copy_from_slice(&bytes[s..s + n]);
        Ok(())
    }

    /// Grow `memory` by `delta` pages, counting the new bytes with what `charge` gives for them: the old size in pages, or `u64::MAX` (and nothing changed)
    /// past the memory's maximum or when `charge` refuses the bytes or there is no memory for them.
    pub fn grow_memory(mc: &Mutation<'scope>, memory: &WasmMemory<'scope>, delta: u64, charge: impl FnOnce(usize) -> Option<ExternalCharge>) -> u64 {
        let page = 1u64 << memory.ty.page_size_log2;
        let old = memory.pages();
        let limit = memory.ty.limits.max.unwrap_or(u64::MAX).min(if memory.ty.page_size_log2 == 16 { MAX_PAGES } else { u64::from(u32::MAX) });
        match old.checked_add(delta) {
            Some(n) if n <= limit => {
                let (Ok(len), Ok(more)) = (usize::try_from(n * page), usize::try_from(delta * page)) else { return u64::MAX };
                let Some(more) = charge(more) else { return u64::MAX };
                if !memory.bytes.grow(len, more) {
                    return u64::MAX;
                }
                js::Js::detach(mc, memory);
                old
            }
            _ => u64::MAX,
        }
    }

    pub fn grow_table(mc: &Mutation<'scope>, table: &WasmTable<'scope>, init: u64, delta: u64) -> u64 {
        let words: Vec<u64> = table.cells().iter().map(WordSlot::get).collect();
        let old = u64::try_from(words.len()).unwrap_or(0);
        let limit = table.ty.limits.max.unwrap_or(u64::from(u32::MAX)).min(MAX_TABLE);
        match old.checked_add(delta) {
            Some(n) if n <= limit => {
                let extra = usize::try_from(delta).unwrap_or(0);
                table.cells.set(mc.gc_scope(), Some(WasmCells::alloc(mc, words.into_iter().chain(core::iter::repeat_n(init, extra)))));
                old
            }
            _ => u64::MAX,
        }
    }

    fn callee(&self, instance: &WasmInstance<'scope>, type_index: u32, r: u64) -> Result<&'scope WasmFunc<'scope>, WasmTrap> {
        let f = Ptr::get::<WasmFunc<'scope>>(r).ok_or(WasmTrap::UninitializedElement)?;
        if self.registry().sub(f.canon, instance.ty(type_index as usize)) { Ok(f) } else { Err(WasmTrap::IndirectCallTypeMismatch) }
    }

    fn throw(&mut self, instance: &WasmInstance<'scope>, tag: usize, base: usize) -> WasmTrap {
        let tag = instance.tags[tag].get();
        let Some(tag) = tag else { return WasmTrap::Unsupported };
        let layout = self.tag_layout(tag.get());
        let w = match WasmObject::exception(self.mc, tag, &layout) {
            Ok(w) => w,
            Err(t) => return t,
        };
        if let Some(obj) = WasmObject::get(w) {
            let mut at = base;
            for &f in &layout.fields {
                let ty = if f.is_vector() { WasmValType::V128 } else { WasmValType::I64 };
                let (v, n) = self.take(at, ty);
                obj.write(self.mc, f, 0, &layout, v);
                at += n;
            }
        }
        self.thrown = w;
        WasmTrap::Exception
    }

    pub fn exception(&self, tag: ScopeLocal<'scope, WasmTag<'scope>>, payload: &[(u64, u128)]) -> u64 {
        let layout = self.tag_layout(tag.get());
        // Not larger than a tag may be, which is far from the limit.
        let w = WasmObject::exception(self.mc, tag, &layout).unwrap_or_default();
        if let Some(obj) = WasmObject::get(w) {
            for (&f, &v) in layout.fields.iter().zip(payload) {
                obj.write(self.mc, f, 0, &layout, v);
            }
        }
        w
    }

    pub fn exception_tag(w: u64) -> Option<ScopeLocal<'scope, WasmTag<'scope>>> {
        WasmObject::get(w).and_then(|o| Ptr::local(o.aux()))
    }

    pub fn exception_payload(&self, w: u64) -> Vec<(u64, u128)> {
        let Some(o) = WasmObject::get(w) else { return Vec::new() };
        let Some(tag) = Ptr::get::<WasmTag<'_>>(o.aux()) else { return Vec::new() };
        let layout = self.tag_layout(tag);
        layout.fields.iter().map(|&f| o.read(f, 0, &layout)).collect()
    }

    fn tag_layout(&self, tag: &WasmTag<'_>) -> Layout {
        match &self.registry().get(tag.canon).sub.composite {
            WasmCompositeType::Func(f) => {
                let storages: Vec<WasmStorageType> = f.params.iter().map(|&p| WasmStorageType::Val(p)).collect();
                storages.iter().collect()
            }
            _ => Layout::default(),
        }
    }

    fn catch(&mut self, frames: &mut Vec<Activation<'scope>>) -> bool {
        let Some(exn) = WasmObject::get(self.thrown) else { return false };
        let tag = exn.aux();
        while let Some(f) = frames.last_mut() {
            let at = u32::try_from(f.pc.saturating_sub(1)).unwrap_or(u32::MAX);
            let inst = f.instance;
            // Handlers are listed inner first: a `try_table` ends before the ones around it.
            let found = f.code.handlers.iter().filter(|h| h.start <= at && at < h.end).flat_map(|h| h.catches.iter()).find(|c| match c.kind {
                WasmCatchKind::Catch | WasmCatchKind::CatchRef => inst.tags[c.tag as usize].get().is_some_and(|t| Ptr::of(t) == tag),
                WasmCatchKind::CatchAll | WasmCatchKind::CatchAllRef => true,
            });
            if let Some(&c) = found {
                f.pc = c.target as usize;
                let mut land = f.fp + c.land as usize;
                if matches!(c.kind, WasmCatchKind::Catch | WasmCatchKind::CatchRef)
                    && let Some(t) = Ptr::get::<WasmTag<'_>>(exn.aux())
                {
                    let layout = self.tag_layout(t);
                    for (&field, v) in layout.fields.iter().zip(self.exception_payload(self.thrown)) {
                        let ty = if field.is_vector() { WasmValType::V128 } else { WasmValType::I64 };
                        land += self.put(land, ty, v);
                    }
                }
                if matches!(c.kind, WasmCatchKind::CatchRef | WasmCatchKind::CatchAllRef) {
                    self.put(land, WasmValType::I64, (self.thrown, 0));
                }
                return true;
            }
            frames.pop();
        }
        false
    }

    /// Runs the one instruction `act` is at, for machine code.
    fn step(&mut self, act: Activation<'scope>) -> Result<(), WasmTrap> {
        let start = act.pc;
        // Machine code charges it
        self.ctx.refund();
        let mut frames: Vec<Activation<'scope>> = vec![act];
        loop {
            match self.run(&mut frames, Some(start)) {
                Err(WasmTrap::Exception) if self.catch(&mut frames) => {}
                r => return r,
            }
        }
    }

    fn call(&mut self, frame: Activation<'scope>) -> Result<(), WasmTrap> {
        let mut frames: Vec<Activation<'scope>> = vec![frame];
        loop {
            match self.run(&mut frames, None) {
                Err(WasmTrap::Exception) if self.catch(&mut frames) => {}
                r => return r,
            }
        }
    }

    /// Whether `w` is a `r`, its concrete type index taken in `instance`.
    pub fn test(&self, instance: &WasmInstance<'_>, w: u64, r: WasmRefType) -> bool {
        let heap = match r.heap {
            j8bytecode::WasmHeapType::Concrete(i) => j8bytecode::WasmHeapType::Concrete(instance.ty(i as usize)),
            h => h,
        };
        self.matches(w, heap, r.nullable)
    }

    pub fn matches(&self, w: u64, heap: j8bytecode::WasmHeapType, nullable: bool) -> bool {
        use j8bytecode::WasmHeapType as H;
        let types = self.registry();
        let h = types.hierarchy(heap);
        let actual = match Word::decode(w, h) {
            Word::Null => return nullable,
            Word::I31(_) => H::I31,
            Word::Host(_) | Word::Js(_) => return matches!(heap, H::Any | H::Extern),
            Word::Func(w) => Ptr::get::<WasmFunc<'_>>(w).map_or(H::None, |f| H::Concrete(f.canon)),
            Word::Object(w) => match h {
                Hierarchy::Exn => H::Exn,
                Hierarchy::Extern => H::Extern,
                _ => match WasmObject::get(w) {
                    Some(o) if o.is_box() => return matches!(heap, H::Any | H::Extern),
                    Some(o) => H::Concrete(o.head()),
                    None => H::None,
                },
            },
        };
        match h {
            Hierarchy::Extern => heap == H::Extern,
            Hierarchy::Exn => heap == H::Exn,
            _ => types.heap_sub(actual, heap),
        }
    }

    fn memarg(code: &Code, k: u16) -> Result<WasmMemArg, WasmTrap> {
        match code.code.constants.get(usize::from(k)) {
            Some(Constant::MemArg(m)) => Ok(*m),
            _ => Err(WasmTrap::Unsupported),
        }
    }

    /// A scalar load or store of kind `op`: `v` the value register, `addr` the address register.
    fn access(&mut self, instance: &'scope WasmInstance<'scope>, op: Op, memory: u32, offset: u64, v: usize, addr: usize) -> Result<(), WasmTrap> {
        let m = instance.memory(memory as usize);
        let size = match op {
            Op::I32Load8S | Op::I32Load8U | Op::I64Load8S | Op::I64Load8U | Op::I32Store8 | Op::I64Store8 => 1,
            Op::I32Load16S | Op::I32Load16U | Op::I64Load16S | Op::I64Load16U | Op::I32Store16 | Op::I64Store16 => 2,
            Op::I32Load | Op::F32Load | Op::I64Load32S | Op::I64Load32U | Op::I32Store | Op::F32Store | Op::I64Store32 => 4,
            Op::I64Load | Op::F64Load | Op::I64Store | Op::F64Store => 8,
            _ => return Err(WasmTrap::Unsupported),
        };
        let at = m.address(self.stack[addr], offset, size)?;
        let bytes = &mut m.data()[at..at + size];
        if matches!(op, Op::I32Store | Op::I64Store | Op::F32Store | Op::F64Store | Op::I32Store8 | Op::I32Store16 | Op::I64Store8 | Op::I64Store16 | Op::I64Store32) {
            bytes.copy_from_slice(&self.stack[v].to_le_bytes()[..size]);
            return Ok(());
        }
        let mut b = [0u8; 8];
        b[..size].copy_from_slice(bytes);
        let raw = u64::from_le_bytes(b);
        self.stack[v] = match op {
            Op::I32Load8S => u64::from(i32::from(raw as u8 as i8).cast_unsigned()),
            Op::I32Load16S => u64::from(i32::from(raw as u16 as i16).cast_unsigned()),
            Op::I64Load8S => i64::from(raw as u8 as i8).cast_unsigned(),
            Op::I64Load16S => i64::from(raw as u16 as i16).cast_unsigned(),
            Op::I64Load32S => i64::from(raw as u32 as i32).cast_unsigned(),
            _ => raw,
        };
        Ok(())
    }

    /// SIMD instructions: their fields in the order of the WebAssembly operator's (see `simd::Vector::run`).
    fn vector(&mut self, instance: &'scope WasmInstance<'scope>, code: &Code, fp: usize, op: Op, w: Insn) -> Result<(), WasmTrap> {
        let (d, a, b) = (u64::from(w.d()), u64::from(w.a()), u64::from(w.b()));
        let constant = |k: u16| code.code.constants.get(usize::from(k));
        let mut k = 0u128;
        let o: [u64; 6] = match op {
            Op::S128Const => {
                if let Some(Constant::V128(v)) = constant(u16::try_from(w.imm32()).unwrap_or(u16::MAX)) {
                    k = u128::from_le_bytes(*v);
                }
                [d, 0, 0, 0, 0, 0]
            }
            Op::I8x16Shuffle => {
                if let Some(Constant::V128(v)) = constant(w.b()) {
                    k = u128::from_le_bytes(*v);
                }
                [d, a, d, 0, 0, 0]
            }
            Op::S128LoadMem
            | Op::S128Load8x8S
            | Op::S128Load8x8U
            | Op::S128Load16x4S
            | Op::S128Load16x4U
            | Op::S128Load32x2S
            | Op::S128Load32x2U
            | Op::S128Load8Splat
            | Op::S128Load16Splat
            | Op::S128Load32Splat
            | Op::S128Load64Splat
            | Op::S128Load32Zero
            | Op::S128Load64Zero => [d, a, 0, b, 0, 0],
            Op::S128StoreMem => [a, d, 0, b, 0, 0],
            Op::S128Load8Lane | Op::S128Load16Lane | Op::S128Load32Lane | Op::S128Load64Lane => {
                let m = Self::memarg(code, w.b())?;
                [d, a, d, u64::from(m.memory), m.offset, u64::from(m.lane)]
            }
            Op::S128Store8Lane | Op::S128Store16Lane | Op::S128Store32Lane | Op::S128Store64Lane => {
                let m = Self::memarg(code, w.b())?;
                [a, d, u64::from(m.memory), m.offset, u64::from(m.lane), 0]
            }
            Op::I8x16ReplaceLane | Op::I16x8ReplaceLane | Op::I32x4ReplaceLane | Op::I64x2ReplaceLane | Op::F32x4ReplaceLane | Op::F64x2ReplaceLane => [d, d, a, b, 0, 0],
            Op::S128Select
            | Op::F32x4Qfma
            | Op::F32x4Qfms
            | Op::F64x2Qfma
            | Op::F64x2Qfms
            | Op::I8x16RelaxedLaneSelect
            | Op::I16x8RelaxedLaneSelect
            | Op::I32x4RelaxedLaneSelect
            | Op::I64x2RelaxedLaneSelect
            | Op::I32x4DotI8x16I7x16AddS => [d, a, b, d, 0, 0],
            _ => [d, a, b, 0, 0, 0],
        };
        simd::Vector { store: self, fp, instance }.run(op, o, k)
    }

    /// A SIMD memory access through `mem.ld` / `mem.st` (another memory or a large offset).
    fn vector_access(&mut self, instance: &'scope WasmInstance<'scope>, fp: usize, m: WasmMemArg, w: Insn) -> Result<(), WasmTrap> {
        let (d, a) = (u64::from(w.d()), u64::from(w.a()));
        let o = if m.op == Op::S128StoreMem { [a, d, u64::from(m.memory), m.offset, 0, 0] } else { [d, a, u64::from(m.memory), m.offset, 0, 0] };
        simd::Vector { store: self, fp, instance }.run(m.op, o, 0)
    }

    #[expect(clippy::too_many_lines, clippy::cast_possible_truncation, reason = "the interpreter loop: one arm per instruction")]
    /// Runs `frames` until they have all returned; with `single`, only the instruction `single` of the one frame
    /// (and whatever it calls), for machine code's `step`.
    fn run(&mut self, frames: &mut Vec<Activation<'scope>>, mut single: Option<usize>) -> Result<(), WasmTrap> {
        let mc = self.mc;
        loop {
            let depth = frames.len();
            let Some(f) = frames.last_mut() else { break };
            if single.is_some_and(|s| depth == 1 && f.pc != s) {
                return Ok(());
            }
            let Some(&w) = f.code.code.insns.get(f.pc) else { return Err(WasmTrap::Unsupported) };
            let Some(op) = w.op() else { return Err(WasmTrap::Unsupported) };
            let at = f.pc;
            f.pc += 1;
            self.ctx.charge();
            let fp = f.fp;
            let (d, a, b) = (fp + usize::from(w.d()), fp + usize::from(w.a()), fp + usize::from(w.b()));
            let target = |off: i64| usize::try_from(i64::try_from(at).unwrap_or(0) + off).unwrap_or(usize::MAX);
            let u32s = |v: u64| u32::try_from(v & u64::from(u32::MAX)).unwrap_or(0);
            match op {
                Op::Jump => f.pc = target(i64::from(w.off())),
                Op::JumpLong => f.pc = target(i64::from(w.imm32().cast_signed())),
                Op::JumpIfZero => {
                    if u32s(self.stack[a]) == 0 {
                        f.pc = target(i64::from(w.off()));
                    }
                }
                Op::JumpIfNonZero => {
                    if u32s(self.stack[a]) != 0 {
                        f.pc = target(i64::from(w.off()));
                    }
                }
                Op::BrOnNull => {
                    if self.stack[a] == 0 {
                        f.pc = target(i64::from(w.off()));
                    }
                }
                Op::BrOnNonNull => {
                    if self.stack[a] != 0 {
                        f.pc = target(i64::from(w.off()));
                    }
                }
                Op::BrOnCast | Op::BrOnCastFail => {
                    let Some(Constant::Cast { to, .. }) = f.code.code.constants.get(usize::from(w.b())) else { return Err(WasmTrap::Unsupported) };
                    let ok = self.test(f.instance, self.stack[a], *to);
                    if ok == (op == Op::BrOnCast) {
                        f.pc = target(i64::from(w.off()));
                    }
                }
                Op::JumpTable32 => {
                    let Some(Constant::JumpTable(cases)) = f.code.code.constants.get(usize::from(w.b())) else { return Err(WasmTrap::Unsupported) };
                    let i = u32s(self.stack[a]) as usize;
                    if let Some(&o) = cases.get(i)
                        && o != u32::MAX
                    {
                        f.pc = at + o as usize;
                    }
                }
                Op::Mov => self.stack[d] = self.stack[a],
                Op::Unreachable => return Err(WasmTrap::Unreachable),
                Op::ReturnN => {
                    let n = usize::from(w.b());
                    self.copy(a, fp, n);
                    frames.pop();
                }
                Op::CallFunction | Op::ReturnCall | Op::CallIndirect | Op::ReturnCallIndirect | Op::CallRef | Op::ReturnCallRef => {
                    self.poll()?;
                    let inst = f.instance;
                    let argc = usize::from(w.a());
                    let base = b;
                    let callee = match op {
                        Op::CallFunction | Op::ReturnCall => inst.func(usize::from(w.d())),
                        Op::CallIndirect | Op::ReturnCallIndirect => {
                            let Some(&Constant::Indirect { table, ty }) = f.code.code.constants.get(usize::from(w.d())) else { return Err(WasmTrap::Unsupported) };
                            let t = inst.table(table as usize);
                            let i = t.index(self.stack[base + argc]);
                            let e = t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::UndefinedElement)?.get();
                            self.callee(inst, ty, e)?
                        }
                        _ => Ptr::get::<WasmFunc<'scope>>(self.stack[base + argc]).ok_or(WasmTrap::NullReference)?,
                    };
                    let mut fp = base;
                    if matches!(op, Op::ReturnCall | Op::ReturnCallIndirect | Op::ReturnCallRef) {
                        let caller = f.fp;
                        self.copy(base, caller, argc);
                        fp = caller;
                        frames.pop();
                        if frames.is_empty() {
                            single = None;
                        }
                    }
                    match callee.instance.get() {
                        None => self.host(callee, fp)?,
                        Some(i) => {
                            if frames.len() >= MAX_DEPTH || self.stack.len() > MOST_STACK {
                                return Err(WasmTrap::CallStackExhausted);
                            }
                            let i = i.get();
                            let code = i.module.code(callee.index);
                            if let Some(m) = WasmJit::jitted(self, &code) {
                                WasmJit::machine(self, m.call, i, &code, fp)?;
                            } else {
                                let next = self.frame(i, code, fp);
                                frames.push(next);
                            }
                        }
                    }
                }
                Op::Select => self.stack[d] = if u32s(self.stack[d]) != 0 { self.stack[a] } else { self.stack[b] },
                Op::GlobalGet => {
                    let g = f.instance.global(w.imm32() as usize);
                    let v = g.get();
                    let ty = g.ty.content;
                    self.put(d, ty, v);
                }
                Op::GlobalSet => {
                    let g = f.instance.global(w.imm32() as usize);
                    let (v, _) = self.take(d, g.ty.content);
                    g.set(mc, v);
                }
                Op::TableGet => {
                    let t = f.instance.table(usize::from(w.b()));
                    let i = t.index(self.stack[a]);
                    self.stack[d] = t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::OutOfBoundsTable)?.get();
                }
                Op::TableSet => {
                    let t = f.instance.table(usize::from(w.b()));
                    let i = t.index(self.stack[a]);
                    let v = self.stack[d];
                    t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::OutOfBoundsTable)?.set(mc.gc_scope(), v);
                }
                Op::TableSize => self.stack[d] = f.instance.table(w.imm32() as usize).cells().len() as u64,
                Op::TableGrow => {
                    let t = f.instance.table(usize::from(w.b()));
                    let (init, n) = (self.stack[d], t.index(self.stack[a]));
                    let old = Self::grow_table(mc, t, init, n);
                    if old != u64::MAX {
                        self.ctx.work(usize::try_from(n).unwrap_or(0));
                    }
                    self.stack[d] = t.index(old);
                }
                Op::TableFill => {
                    let t = f.instance.table(usize::from(w.d()));
                    let (i, v, n) = (t.index(self.stack[b]), self.stack[b + 1], t.index(self.stack[b + 2]));
                    let (i, n) = (usize::try_from(i).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let cells = t.cells();
                    if i.checked_add(n).is_none_or(|e| e > cells.len()) {
                        return Err(WasmTrap::OutOfBoundsTable);
                    }
                    self.ctx.work(n);
                    for c in &cells[i..i + n] {
                        c.set(mc.gc_scope(), v);
                    }
                }
                Op::TableCopy => {
                    let (dt, st) = (f.instance.table(usize::from(w.d())), f.instance.table(usize::from(w.a())));
                    let (dd, s, n) = (dt.index(self.stack[b]), st.index(self.stack[b + 1]), self.stack[b + 2]);
                    let n = if dt.ty.table64 && st.ty.table64 { n } else { n & u64::from(u32::MAX) };
                    let (dd, s, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let (dst, src) = (dt.cells(), st.cells());
                    if s.checked_add(n).is_none_or(|e| e > src.len()) || dd.checked_add(n).is_none_or(|e| e > dst.len()) {
                        return Err(WasmTrap::OutOfBoundsTable);
                    }
                    self.ctx.work(n);
                    let words: Vec<u64> = src[s..s + n].iter().map(WordSlot::get).collect();
                    for (c, x) in dst[dd..dd + n].iter().zip(words) {
                        c.set(mc.gc_scope(), x);
                    }
                }
                Op::TableInit => {
                    let t = f.instance.table(usize::from(w.d()));
                    let (dd, s, n) = (t.index(self.stack[b]), u32s(self.stack[b + 1]), u32s(self.stack[b + 2]));
                    Self::table_init(mc, f.instance, u32::from(w.d()), u32::from(w.a()), dd, u64::from(s), u64::from(n))?;
                    self.ctx.work(n as usize);
                }
                Op::ElemDrop => f.instance.elems[w.imm32() as usize].set(mc.gc_scope(), None),
                Op::DataDrop => f.instance.data[w.imm32() as usize].set(true),
                Op::ThrowTag => {
                    let inst = f.instance;
                    return Err(self.throw(inst, usize::from(w.d()), b));
                }
                Op::ThrowRef => {
                    let x = self.stack[a];
                    if x == 0 {
                        return Err(WasmTrap::NullReference);
                    }
                    self.thrown = x;
                    return Err(WasmTrap::Exception);
                }
                Op::MemoryInit => {
                    let (dd, s, n) = (self.stack[b], u32s(self.stack[b + 1]), u32s(self.stack[b + 2]));
                    Self::memory_init(f.instance, u32::from(w.d()), u32::from(w.a()), dd, u64::from(s), u64::from(n))?;
                    self.ctx.work(n as usize / WasmCtx::BYTES);
                }
                Op::MemoryCopy => {
                    let (dm, sm) = (f.instance.memory(usize::from(w.d())), f.instance.memory(usize::from(w.a())));
                    let (dd, s, n) = (dm.index(self.stack[b]), sm.index(self.stack[b + 1]), self.stack[b + 2]);
                    let n = if dm.ty.memory64 && sm.ty.memory64 { n } else { n & u64::from(u32::MAX) };
                    let (dd, s, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    if s.checked_add(n).is_none_or(|e| e > sm.data().len()) || dd.checked_add(n).is_none_or(|e| e > dm.data().len()) {
                        return Err(WasmTrap::OutOfBoundsMemory);
                    }
                    self.ctx.work(n / WasmCtx::BYTES);
                    if core::ptr::eq(dm, sm) {
                        dm.data().copy_within(s..s + n, dd);
                    } else {
                        let src: Vec<u8> = sm.data()[s..s + n].to_vec();
                        dm.data()[dd..dd + n].copy_from_slice(&src);
                    }
                }
                Op::MemoryFill => {
                    let m = f.instance.memory(usize::from(w.d()));
                    let (dd, v, n) = (m.index(self.stack[b]), self.stack[b + 1] as u8, m.index(self.stack[b + 2]));
                    let (dd, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let mem = m.data();
                    if dd.checked_add(n).is_none_or(|e| e > mem.len()) {
                        return Err(WasmTrap::OutOfBoundsMemory);
                    }
                    self.ctx.work(n / WasmCtx::BYTES);
                    mem[dd..dd + n].fill(v);
                }
                Op::MemorySize => self.stack[d] = f.instance.memory(w.imm32() as usize).pages(),
                Op::MemoryGrow => {
                    let m = f.instance.memory(usize::from(w.b()));
                    let n = m.index(self.stack[a]);
                    let host = &mut *self.host;
                    let old = Self::grow_memory(mc, m, n, |bytes| host.charge(mc, bytes));
                    self.stack[d] = m.index(old);
                }
                Op::LoadInt32 => self.stack[d] = u64::from(w.imm32()),
                Op::LoadInt64 => self.stack[d] = i64::from(w.imm32().cast_signed()).cast_unsigned(),
                Op::LoadBits => {
                    let Some(&Constant::Bits(v)) = f.code.code.constants.get(w.imm32() as usize) else { return Err(WasmTrap::Unsupported) };
                    self.stack[d] = v;
                }
                Op::RefNull => self.stack[d] = 0,
                Op::RefFunc => self.stack[d] = f.instance.funcs[w.imm32() as usize].get().map_or(0, Ptr::of),
                Op::I32Load
                | Op::I64Load
                | Op::F32Load
                | Op::F64Load
                | Op::I32Load8S
                | Op::I32Load8U
                | Op::I32Load16S
                | Op::I32Load16U
                | Op::I64Load8S
                | Op::I64Load8U
                | Op::I64Load16S
                | Op::I64Load16U
                | Op::I64Load32S
                | Op::I64Load32U
                | Op::I32Store
                | Op::I64Store
                | Op::F32Store
                | Op::F64Store
                | Op::I32Store8
                | Op::I32Store16
                | Op::I64Store8
                | Op::I64Store16
                | Op::I64Store32 => {
                    let inst = f.instance;
                    self.access(inst, op, 0, u64::from(w.b()), d, a)?;
                }
                Op::MemLoad | Op::MemStore => {
                    let m = Self::memarg(&f.code, w.b())?;
                    if m.op.spec().ext() == j8bytecode::Ext::V {
                        let inst = f.instance;
                        self.vector_access(inst, fp, m, w)?;
                    } else {
                        let inst = f.instance;
                        self.access(inst, m.op, m.memory, m.offset, d, a)?;
                    }
                }
                _ if op.spec().ext() == j8bytecode::Ext::V => {
                    let inst = f.instance;
                    self.vector(inst, &f.code, fp, op, w)?;
                }
                Op::StructNew
                | Op::StructNewDefault
                | Op::StructGet
                | Op::StructGetS
                | Op::StructGetU
                | Op::StructSet
                | Op::ArrayNew
                | Op::ArrayNewDefault
                | Op::ArrayNewFixed
                | Op::ArrayNewData
                | Op::ArrayNewElem
                | Op::ArrayGet
                | Op::ArrayGetS
                | Op::ArrayGetU
                | Op::ArraySet
                | Op::ArrayLen
                | Op::ArrayFill
                | Op::ArrayCopy
                | Op::ArrayInitData
                | Op::ArrayInitElem
                | Op::RefTest
                | Op::RefTestNull
                | Op::RefCast
                | Op::RefCastNull
                | Op::AnyConvertExtern
                | Op::ExternConvertAny
                | Op::RefI31
                | Op::I31GetS
                | Op::I31GetU => {
                    Objects { store: self, fp, instance: f.instance, code: &f.code.code }.run(op, w)?;
                }
                op => match WasmScalar::eval(op, self.stack[a], self.stack[b])? {
                    Some(v) => self.stack[d] = v,
                    None => return Err(WasmTrap::Unsupported),
                },
            }
            // A back edge.
            let jumps = matches!(op, Op::Jump | Op::JumpLong | Op::JumpIfZero | Op::JumpIfNonZero);
            let jumps_too = || matches!(op, Op::JumpTable32 | Op::BrOnNull | Op::BrOnNonNull | Op::BrOnCast | Op::BrOnCastFail);
            if (jumps || jumps_too()) && single.is_none() && frames.last().is_some_and(|f| f.pc <= at) {
                self.poll()?;
                // Machine code is entered at the loops of these.
                if self.tier.is_some() && jumps {
                    WasmJit::osr(self, frames)?;
                }
            }
        }
        Ok(())
    }
}

struct WasmScalar;

trait Truncate: Copy + PartialOrd {
    fn nan(self) -> bool;
    fn whole(self) -> Self;
}

impl Truncate for f32 {
    fn nan(self) -> bool {
        self.is_nan()
    }

    fn whole(self) -> Self {
        self.trunc()
    }
}

impl Truncate for f64 {
    fn nan(self) -> bool {
        self.is_nan()
    }

    fn whole(self) -> Self {
        self.trunc()
    }
}

impl WasmScalar {
    fn trunc<T: Truncate>(x: T, lo: T, hi: T, out: impl FnOnce(T) -> u64) -> Result<u64, WasmTrap> {
        if x.nan() {
            return Err(WasmTrap::InvalidConversion);
        }
        let t = x.whole();
        if !(t > lo && t < hi) {
            return Err(WasmTrap::IntegerOverflow);
        }
        Ok(out(t))
    }

    #[inline]
    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::cast_precision_loss,
        clippy::float_cmp,
        reason = "one arm per scalar bytecode, with WebAssembly's wrapping and bit-level numeric semantics"
    )]
    fn eval(op: Op, x0: u64, y0: u64) -> Result<Option<u64>, WasmTrap> {
        let i32s = |v: i32| u64::from(v.cast_unsigned());
        let u32s = |v: u32| u64::from(v);
        let f32s = |v: f32| u64::from(v.to_bits());
        let f64s = |v: f64| v.to_bits();
        let b = |v: bool| u64::from(v);
        Ok(Some(match op {
            Op::RefIsNull => b(x0 == 0),
            Op::RefAsNonNull => {
                let v = x0;
                if v == 0 {
                    return Err(WasmTrap::NullReference);
                }
                v
            }
            Op::Add32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_add(y))
            }
            Op::Sub32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_sub(y))
            }
            Op::Mul32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_mul(y))
            }
            Op::DivS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                i32s(x.checked_div(y).ok_or(WasmTrap::IntegerOverflow)?)
            }
            Op::DivU | Op::RemU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                u32s(if op == Op::DivU { x / y } else { x % y })
            }
            Op::RemS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                i32s(x.wrapping_rem(y))
            }
            Op::And32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x & y)
            }
            Op::Or32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x | y)
            }
            Op::Xor32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x ^ y)
            }
            Op::Shl32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.wrapping_shl(y))
            }
            Op::Sar32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_shr(y.cast_unsigned()))
            }
            Op::Shr32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.wrapping_shr(y))
            }
            Op::Rotl => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.rotate_left(y % 32))
            }
            Op::Rotr => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.rotate_right(y % 32))
            }
            Op::Clz => {
                let x = Slot(x0).u32();
                u32s(x.leading_zeros())
            }
            Op::Ctz => {
                let x = Slot(x0).u32();
                u32s(x.trailing_zeros())
            }
            Op::Popcnt => {
                let x = Slot(x0).u32();
                u32s(x.count_ones())
            }
            Op::Eqz => {
                let x = Slot(x0).u32();
                b(x == 0)
            }
            Op::Seq32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x == y)
            }
            Op::Sne32 => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x != y)
            }
            Op::Slt32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x < y)
            }
            Op::SltU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x < y)
            }
            Op::Sgt32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x > y)
            }
            Op::SgtU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x > y)
            }
            Op::Sle32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x <= y)
            }
            Op::SleU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x <= y)
            }
            Op::Sge32 => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x >= y)
            }
            Op::SgeU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x >= y)
            }
            Op::Add64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_add(y) as u64
            }
            Op::Sub64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_sub(y) as u64
            }
            Op::Mul64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_mul(y) as u64
            }
            Op::DivS64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                x.checked_div(y).ok_or(WasmTrap::IntegerOverflow)? as u64
            }
            Op::DivU64 | Op::RemU64 => {
                let (x, y) = (x0, y0);
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                if op == Op::DivU64 { x / y } else { x % y }
            }
            Op::RemS64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                x.wrapping_rem(y) as u64
            }
            Op::And64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x & y
            }
            Op::Or64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x | y
            }
            Op::Xor64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x ^ y
            }
            Op::Shl64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.wrapping_shl(y as u32)
            }
            Op::Sar64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_shr(y as u32) as u64
            }
            Op::Shr64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.wrapping_shr(y as u32)
            }
            Op::Rotl64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.rotate_left((y % 64) as u32)
            }
            Op::Rotr64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.rotate_right((y % 64) as u32)
            }
            Op::Clz64 => {
                let x = Slot(x0).u64();
                u64::from(x.leading_zeros())
            }
            Op::Ctz64 => {
                let x = Slot(x0).u64();
                u64::from(x.trailing_zeros())
            }
            Op::Popcnt64 => {
                let x = Slot(x0).u64();
                u64::from(x.count_ones())
            }
            Op::Eqz64 => {
                let x = Slot(x0).u64();
                b(x == 0)
            }
            Op::Seq64 | Op::RefEq => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x == y)
            }
            Op::Sne64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x != y)
            }
            Op::Slt64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x < y)
            }
            Op::SltU64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x < y)
            }
            Op::Sgt64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x > y)
            }
            Op::SgtU64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x > y)
            }
            Op::Sle64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x <= y)
            }
            Op::SleU64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x <= y)
            }
            Op::Sge64 => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x >= y)
            }
            Op::SgeU64 => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x >= y)
            }
            Op::F32Eq => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x == y)
            }
            Op::F32Ne => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x != y)
            }
            Op::F32Lt => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x < y)
            }
            Op::F32Gt => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x > y)
            }
            Op::F32Le => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x <= y)
            }
            Op::F32Ge => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x >= y)
            }
            Op::FEq => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x == y)
            }
            Op::FNe => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x != y)
            }
            Op::FLt => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x < y)
            }
            Op::FGt => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x > y)
            }
            Op::FLe => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x <= y)
            }
            Op::FGe => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x >= y)
            }
            Op::F32Abs => {
                let x = Slot(x0).u32();
                u32s(x & 0x7fff_ffff)
            }
            Op::F32Neg => {
                let x = Slot(x0).u32();
                u32s(x ^ 0x8000_0000)
            }
            Op::F32Ceil => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.ceil() })
            }
            Op::F32Floor => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.floor() })
            }
            Op::F32Trunc => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.trunc() })
            }
            Op::F32Nearest => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.round_ties_even() })
            }
            Op::F32Sqrt => {
                let x = Slot(x0).f32();
                f32s(x.sqrt())
            }
            Op::F32Add => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x + y)
            }
            Op::F32Sub => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x - y)
            }
            Op::F32Mul => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x * y)
            }
            Op::F32Div => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x / y)
            }
            Op::F32Min => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(Float::min32(x, y))
            }
            Op::F32Max => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(Float::max32(x, y))
            }
            Op::F32CopySign => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s((x & 0x7fff_ffff) | (y & 0x8000_0000))
            }
            Op::FAbs => {
                let x = Slot(x0).u64();
                x & 0x7fff_ffff_ffff_ffff
            }
            Op::FNeg => {
                let x = Slot(x0).u64();
                x ^ 0x8000_0000_0000_0000
            }
            Op::FCeil => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.ceil() })
            }
            Op::FFloor => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.floor() })
            }
            Op::FTrunc => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.trunc() })
            }
            Op::FNearest => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.round_ties_even() })
            }
            Op::FSqrt => {
                let x = Slot(x0).f64();
                f64s(x.sqrt())
            }
            Op::FAdd => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x + y)
            }
            Op::FSub => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x - y)
            }
            Op::FMul => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x * y)
            }
            Op::FDiv => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x / y)
            }
            Op::FMin => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(Float::min64(x, y))
            }
            Op::FMax => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(Float::max64(x, y))
            }
            Op::FCopySign => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                (x & 0x7fff_ffff_ffff_ffff) | (y & 0x8000_0000_0000_0000)
            }
            Op::WrapI64 => {
                let x = Slot(x0).u64();
                x & u64::from(u32::MAX)
            }
            Op::I32SConvertF32 => Self::trunc(Slot(x0).f32(), -2_147_483_904.0_f32, 2_147_483_648.0_f32, |t| i32s(t as i32))?,
            Op::I32UConvertF32 => Self::trunc(Slot(x0).f32(), -1.0_f32, 4_294_967_296.0_f32, |t| u32s(t as u32))?,
            Op::I32SConvertF64 => Self::trunc(Slot(x0).f64(), -2_147_483_649.0_f64, 2_147_483_648.0_f64, |t| i32s(t as i32))?,
            Op::I32UConvertF64 => Self::trunc(Slot(x0).f64(), -1.0_f64, 4_294_967_296.0_f64, |t| u32s(t as u32))?,
            Op::I64SConvertF32 => Self::trunc(Slot(x0).f32(), -9_223_373_136_366_403_584.0_f32, 9_223_372_036_854_775_808.0_f32, |t| (t as i64) as u64)?,
            Op::I64UConvertF32 => Self::trunc(Slot(x0).f32(), -1.0_f32, 18_446_744_073_709_551_616.0_f32, |t| t as u64)?,
            Op::I64SConvertF64 => Self::trunc(Slot(x0).f64(), -9_223_372_036_854_777_856.0_f64, 9_223_372_036_854_775_808.0_f64, |t| (t as i64) as u64)?,
            Op::I64UConvertF64 => Self::trunc(Slot(x0).f64(), -1.0_f64, 18_446_744_073_709_551_616.0_f64, |t| t as u64)?,
            Op::I32SConvertSatF32 => {
                let x = Slot(x0).f32();
                i32s(x as i32)
            }
            Op::I32UConvertSatF32 => {
                let x = Slot(x0).f32();
                u32s(x as u32)
            }
            Op::I32SConvertSatF64 => {
                let x = Slot(x0).f64();
                i32s(x as i32)
            }
            Op::I32UConvertSatF64 => {
                let x = Slot(x0).f64();
                u32s(x as u32)
            }
            Op::I64SConvertSatF32 => {
                let x = Slot(x0).f32();
                (x as i64) as u64
            }
            Op::I64UConvertSatF32 => {
                let x = Slot(x0).f32();
                x as u64
            }
            Op::I64SConvertSatF64 => {
                let x = Slot(x0).f64();
                (x as i64) as u64
            }
            Op::I64UConvertSatF64 => {
                let x = Slot(x0).f64();
                x as u64
            }
            Op::ExtendI32S => {
                let x = Slot(x0).i32();
                i64::from(x) as u64
            }
            Op::ExtendI32U => {
                let x = Slot(x0).u32();
                u64::from(x)
            }
            Op::F32SConvertI32 => {
                let x = Slot(x0).i32();
                f32s(x as f32)
            }
            Op::F32UConvertI32 => {
                let x = Slot(x0).u32();
                f32s(x as f32)
            }
            Op::F32SConvertI64 => {
                let x = Slot(x0).i64();
                f32s(x as f32)
            }
            Op::F32UConvertI64 => {
                let x = Slot(x0).u64();
                f32s(x as f32)
            }
            Op::F32ConvertF64 => {
                let x = Slot(x0).f64();
                f32s(x as f32)
            }
            Op::F64SConvertI32 => {
                let x = Slot(x0).i32();
                f64s(f64::from(x))
            }
            Op::F64UConvertI32 => {
                let x = Slot(x0).u32();
                f64s(f64::from(x))
            }
            Op::F64SConvertI64 => {
                let x = Slot(x0).i64();
                f64s(x as f64)
            }
            Op::F64UConvertI64 => {
                let x = Slot(x0).u64();
                f64s(x as f64)
            }
            Op::F64ConvertF32 => {
                let x = Slot(x0).f32();
                f64s(f64::from(x))
            }
            Op::I32ReinterpretF32 | Op::F32ReinterpretI32 => {
                let x = Slot(x0).u32();
                u32s(x)
            }
            Op::I64ReinterpretF64 | Op::F64ReinterpretI64 => Slot(x0).u64(),
            Op::Sext8 => {
                let x = Slot(x0).u32();
                i32s(i32::from(x as u8 as i8))
            }
            Op::Sext16 => {
                let x = Slot(x0).u32();
                i32s(i32::from(x as u16 as i16))
            }
            Op::Sext8To64 => {
                let x = Slot(x0).u64();
                i64::from(x as u8 as i8) as u64
            }
            Op::Sext16To64 => {
                let x = Slot(x0).u64();
                i64::from(x as u16 as i16) as u64
            }
            Op::Sext32To64 => {
                let x = Slot(x0).u64();
                i64::from(x as u32 as i32) as u64
            }
            _ => return Ok(None),
        }))
    }
}

impl Slot {
    fn i64(self) -> i64 {
        self.0.cast_signed()
    }

    fn u64(self) -> u64 {
        self.0
    }
}

struct Float;

impl Float {
    fn min32(x: f32, y: f32) -> f32 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f32::from_bits(x.to_bits() | y.to_bits())
        } else {
            x.min(y)
        }
    }

    fn max32(x: f32, y: f32) -> f32 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f32::from_bits(x.to_bits() & y.to_bits())
        } else {
            x.max(y)
        }
    }

    fn min64(x: f64, y: f64) -> f64 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f64::from_bits(x.to_bits() | y.to_bits())
        } else {
            x.min(y)
        }
    }

    fn max64(x: f64, y: f64) -> f64 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f64::from_bits(x.to_bits() & y.to_bits())
        } else {
            x.max(y)
        }
    }
}
