#![cfg_attr(tail_calls, feature(explicit_tail_calls, rust_preserve_none_cc))]
#![cfg_attr(tail_calls, expect(incomplete_features, reason = "explicit tail calls are what threaded dispatch needs"))]
extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::TypeId;

use core::cell::{Cell, OnceCell, RefCell, UnsafeCell};
use core::ptr::NonNull;

use j8bytecode::{Constant, Context, FeedbackKind, FunctionKind, Intrinsic, Kept, LiteralValue, Op, Runtime, ScopeInfo, ScopeType, Table, Unit as CodeUnit};
use j8compiler::Compile;
use j8framework::{
    Closure, Code, Collect, ContextKind, ContextName, ContextShape, Env, Error, ErrorKind, FuncId, FunctionInfo, GcSlot, Image, Invoke, JsEnv, JsObject, KeptString, Lazy, ObjectData, ObjectKind, Property, Resume, Scope,
    ScopeLocal, ScriptInfo, ScriptText, ShapeId, ShapeKey, Slot, Step, Value, ValueKind,
};
use j8lockfree::SegVec;

mod bindings;
mod cache;
mod debug;
mod event_loop;
mod evals;
mod given;
mod ic;
#[cfg(tail_calls)]
mod counted;
mod interp;
mod interrupt;
mod jit;
mod lookups;
mod machine;
mod meter;
mod module;
mod naming;
pub use module::ModuleHooks;
mod scopes;
mod source;
mod tails;
mod twins;
mod wasm;
use module::EVAL_FILE;

pub use cache::CodeCache;
pub use debug::{Action, Breakpoint, BreakpointId, Debugger, PauseOnExceptions, Paused, Reason, ScopeKind, ScopeView};
pub use event_loop::{CHECK, EventLoop, EventLoopSet, Reclaimer, SLICE, Ticket};
pub use interrupt::Interrupter;
pub use jit::{CallSeen, Compiled, DeoptFrame, Entry, Function as JitFunction, GlobalFeedback, Nature, PropertyFeedback, ScopeLayout, Shelf, StringFeedback, Tier, Tiered, TypeHistory};
pub use bindings::Import;
pub use machine::{CacheLayout, CallLayout, Called, Direct, Gives, GlobalLayout, Helpers, Hint, InContext, Launcher, Machine, MachineCtx, MachineJob, Marked, Site, Source, set_trusts};
pub use ic::{Case, Reaches, Shapes, What};
pub use meter::{Meter, Purse, Usage, Verdict};
pub use wasm::{
    CellsBrand, FuncBrand, GlobalBrand, InstanceBrand, MemoryBrand, TableBrand, TagBrand, TypesBrand, WasmCells, WasmCompiled, WasmCtx, WasmExtern, WasmFunc, WasmGlobal, WasmHost, WasmInstance,
    WasmInstantiateError, WasmField, WasmJitFunction, WasmLinkError, WasmMake, WasmMachine, WasmMemory, WasmMemoryOwner, WasmObject, WasmRef, WasmShared, WasmStore, WasmSupertypes, WasmTable, WasmTableLayout, WasmTag, WasmThrow, WasmTrap, WasmTypeOf, WasmTypes, WasmValue, WebAssembly,
};

const STACK_LIMIT: usize = 10_000;

pub struct Depth<'e> {
    cell: &'e Cell<usize>,
    saved: usize,
}

impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.cell.set(self.saved);
    }
}

const REGEXP_FLAGS: [(u8, u16); 8] = [(b'd', 1 << 7), (b'g', 1), (b'i', 1 << 1), (b'm', 1 << 2), (b's', 1 << 5), (b'u', 1 << 4), (b'v', 1 << 8), (b'y', 1 << 3)];

const SCRIPT_THIS: &str = "this";

const RESUME_RETHROW: f64 = 3.0;

const FRAMES_RESERVED: usize = 32;

const SPARE_FRAMES: usize = 8;

/// How many executions are kept for the calls that native functions make, and the registers of the largest that is.
const SPARE_STATES: usize = 8;
const SPARE_STATE_REGS: usize = (1 << 10) + 2 * machine::MachineCtx::MERGED;

const CHECK_STEPS: usize = 32768;

/// No inline cache: the instruction has no property or global feedback.
const NO_IC: u32 = u32::MAX;

const NO_KIND: u8 = u8::MAX;
/// In its place if there was none, but a proxy.
const PROXY_KIND: u8 = u8::MAX - 1;

/// A frame whose result nobody reads: the bottom frame of an execution.
const NO_RESULT: usize = usize::MAX;

/// Interpreter data and feedback, built the first time a function runs or is inspected.
#[repr(C)]
struct ExecutionData {
    // What a call reads comes first and together.
    heat: machine::Heat,
    /// The function reads its arguments after the prologue: `arguments`, a rest parameter or `new.fwd`.
    keeps_args: bool,
    /// Whether it looks at `new.target`.
    asks_target: bool,
    /// It is a derived constructor that only calls its parent.
    forwards: bool,
    params: u16,
    registers: u16,
    /// What this is made for, which goes at the same time.
    code: Arc<j8bytecode::Code>,
    ics: Table<ic::Ic>,
    /// The names of the properties that those are for, once asked for.
    names: Table<Cell<lookups::Name>>,
    globals: Table<ic::GlobalIc>,
    imports: Table<bindings::Import>,
    /// The string constants loaded so far, by constant index.
    strings: Table<KeptString>,
    /// The feedback of each instruction, by instruction index: an index into `ics` for property feedback, into `calls` for a plain call, into
    /// `globals` for global feedback, into `imports` for imports, into `types` for a type history, into `loops` for a back-edge counter, `NO_IC`
    /// for none.
    feedback: Table<u32>,
    /// Only when `records`.
    types: OnceCell<Table<ic::TypeHistory>>,
    loops: Table<Cell<u32>>,
    /// For the instructions that read or write elements: the kind of typed array they last did it with, or [`NO_KIND`].
    kinds: Table<Cell<u8>>,
    /// For the instructions that make objects, functions and contexts.
    images: Table<Image>,
    /// Call feedback, sorted by instruction index (Discussion #153, 6b). Only when `records`.
    calls: OnceCell<Table<(u32, ic::CallIc)>>,
    /// The shape an object literal built from each constant had, by constant index.
    literals: OnceCell<Table<Cell<Option<ShapeKey>>>>,
    /// By the same constants: the strings in them.
    literal_texts: OnceCell<Table<Table<KeptString>>>,
    /// The module it is in, once it read an import.
    module: Cell<Option<u32>>,
    /// The register a generator or async function keeps its generator object in.
    generator: Option<u16>,
    /// What it returns, if that is all it does.
    given: OnceCell<Option<given::Given>>,
    /// Instructions a debugger breaks at.
    armed: OnceCell<Box<[Cell<bool>]>>,
    /// Each instruction's handler, by its place among them all (direct threading), rewritten in place: see `record_types`.
    handlers: Table<Cell<interp::HandlerIndex>>,
    /// The handlers record type histories. Only a tier reads them, so the handlers start without and an executor with
    /// a tier rewrites them before it interprets the code ([`ExecutionData::record_types`]).
    records: Cell<bool>,
}

impl ExecutionData {
    fn armed(&self) -> &[Cell<bool>] {
        self.armed.get_or_init(|| self.feedback.iter().map(|_| Cell::new(false)).collect())
    }

    fn is_armed(&self, at: usize) -> bool {
        self.armed.get().is_some_and(|a| a[at].get())
    }

    #[cold]
    fn new(code: &Arc<j8bytecode::Code>) -> Self {
        let (mut properties, mut globals, mut types, mut loops, mut kinds, mut imports, mut images) = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
        let mut calls = 0u32;
        let (mut asks_target, mut forwards_args) = (false, false);
        // It may look at its own property `arguments`, see `told_of`.
        let mut keeps_args = code.constants.iter().any(|c| matches!(c, Constant::String(name) if **name == *"arguments"));
        let next = |count: &mut u32| {
            let i = *count;
            *count += 1;
            i
        };
        // Sanderling: decode `w.op()` once per instruction (eliminating the redundant `Self::is_call(w)` decode).
        let feedback = code
            .insns
            .iter()
            .map(|w| {
                // Collect frame requirements while assigning feedback slots.
                let op = w.op();
                match op {
                    Some(Op::ConstructForward) => {
                        forwards_args = true;
                        keeps_args = true;
                    }
                    Some(Op::NewMappedArguments | Op::NewUnmappedArguments | Op::NewRestParameter | Op::ArgumentsLength | Op::ArgumentsAt | Op::CallArguments | Op::ApplyArguments | Op::ConstructArguments) => keeps_args = true,
                    Some(Op::LoadNewTarget) => asks_target = true,
                    _ => {}
                }
                if matches!(op, Some(Op::Call | Op::CallNamed | Op::CallGlobal | Op::Construct)) {
                    calls += 1;
                }
                match op {
                    Some(Op::Call) => calls - 1,
                    Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::CallNamed) => next(&mut properties),
                    Some(Op::LoadGlobal | Op::LoadGlobalTypeof | Op::StoreGlobal | Op::StoreGlobalSloppy | Op::CallGlobal) => next(&mut globals),
                    Some(Op::LoadModule) => next(&mut imports),
                    Some(Op::GetKeyed | Op::SetKeyed | Op::SetKeyedSloppy) => next(&mut kinds),
                    Some(Op::NewClosure | Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty | Op::NewFunctionContext | Op::NewBlockContext | Op::Construct) => next(&mut images),
                    Some(op) => match op.spec().feedback() {
                        FeedbackKind::TypeHistory => next(&mut types),
                        FeedbackKind::LoopCounter => next(&mut loops),
                        _ => NO_IC,
                    },
                    None => NO_IC,
                }
            })
            .collect();
        let forwards = forwards_args
            && code.insns.iter().all(|w| {
                // Fields and private methods would take others.
                let checks = matches!(w.op(), Some(Op::FindConstructor | Op::CheckSuperConstructor | Op::CheckSuperNotCalled | Op::CheckSuperCalled | Op::JumpIfTrue | Op::JumpIfUndefined | Op::JumpIfNotUndefined | Op::JumpIfReceiver | Op::ConstructForward | Op::Return));
                checks || matches!(w.op(), Some(Op::LoadNewTarget | Op::LoadHole | Op::LoadUndefined | Op::Mov | Op::ContextOf))
            });
        let generator = code.insns.iter().take(4).find(|w| w.raw_op() == Op::LoadNewTarget.code()).map(|w| w.d());
        Self {
            code: Arc::clone(code),
            feedback,
            ics: (0..properties).map(|_| ic::Ic::default()).collect(),
            names: (0..properties).map(|_| Cell::default()).collect(),
            globals: (0..globals).map(|_| ic::GlobalIc::default()).collect(),
            imports: (0..imports).map(|_| bindings::Import::default()).collect(),
            types: OnceCell::new(),
            loops: (0..loops).map(|_| Cell::new(0)).collect(),
            kinds: (0..kinds).map(|_| Cell::new(NO_KIND)).collect(),
            images: (0..images).map(|_| Image::default()).collect(),
            calls: OnceCell::new(),
            literals: OnceCell::new(),
            literal_texts: OnceCell::new(),
            strings: code.constants.iter().map(|_| KeptString::default()).collect(),
            keeps_args,
            forwards,
            asks_target,
            params: code.params,
            registers: code.registers,
            module: Cell::new(None),
            generator,
            given: OnceCell::new(),
            armed: OnceCell::new(),
            handlers: code.insns.iter().map(|&w| Cell::new(interp::HandlerIndex::of(w, false))).collect(),
            records: Cell::new(false),
            heat: machine::Heat::default(),
        }
    }

    /// From now on the instructions record their type histories and what they call, for a tier.
    #[inline]
    fn record_types(&self, code: &j8bytecode::Code) {
        if !self.records.replace(true) {
            self.types.get_or_init(|| {
                let types = code.insns.iter().filter_map(|w| w.op()).filter(|op| matches!(op.spec().feedback(), FeedbackKind::TypeHistory));
                types.map(|_| ic::TypeHistory::default()).collect()
            });
            self.record_calls(code);
            for (h, &w) in self.handlers.iter().zip(&code.insns) {
                h.set(interp::HandlerIndex::of(w, true));
            }
        }
    }

    /// From now on the instructions record what they call.
    fn record_calls(&self, code: &j8bytecode::Code) {
        self.calls.get_or_init(|| {
            let calls = code.insns.iter().zip(0..).filter(|(w, _)| Self::is_call(w));
            calls.map(|(_, pc)| (pc, ic::CallIc::default())).collect()
        });
    }

    /// Whether there is call feedback for the instruction.
    // Sanderling: compare raw 12-bit opcodes directly to avoid `Op::from_code` table decode.
    #[inline]
    fn is_call(w: &j8bytecode::Insn) -> bool {
        const CALL: u16 = Op::Call.code();
        const CALL_NAMED: u16 = Op::CallNamed.code();
        const CALL_GLOBAL: u16 = Op::CallGlobal.code();
        const CONSTRUCT: u16 = Op::Construct.code();
        matches!(w.raw_op(), CALL | CALL_NAMED | CALL_GLOBAL | CONSTRUCT)
    }

    /// Of the instruction at `pc`, which makes something.
    #[inline]
    fn image(&self, pc: usize) -> &Image {
        &self.images[self.feedback[pc] as usize]
    }

    #[inline]
    fn property_ic(&self, pc: usize) -> &ic::Ic {
        &self.ics[self.feedback[pc] as usize]
    }

    /// As [`Self::property_ic`], for the handler of an instruction that has one.
    ///
    /// # Safety
    /// `pc` is one of the function's instructions.
    #[inline]
    unsafe fn property_ic_here(&self, pc: usize) -> &ic::Ic {
        debug_assert!(pc < self.feedback.len(), "feedback for each instruction");
        // SAFETY: `ExecutionData::new` makes the feedback of each instruction, and the list never changes its length.
        &self.ics[unsafe { *self.feedback.get_unchecked(pc) } as usize]
    }

    /// The number of `name`, which is that of the property instruction at `pc`.
    #[inline]
    fn property_name(&self, exe: &Executor<'_>, pc: usize, name: &str) -> lookups::Name {
        let known = &self.names[self.feedback[pc] as usize];
        if known.get() == lookups::Name::default() {
            known.set(exe.lookups.name(name));
        }
        known.get()
    }

    /// The number of the name of the property that instruction `pc` is for, or 0 if nobody asked for it yet.
    #[inline]
    fn known_name(&self, pc: usize) -> lookups::Name {
        self.names[self.feedback[pc] as usize].get()
    }

    #[inline]
    fn global_ic(&self, pc: usize) -> &ic::GlobalIc {
        &self.globals[self.feedback[pc] as usize]
    }

    /// The type history of the arithmetic or compare instruction `pc`.
    #[inline]
    fn type_history(&self, pc: usize) -> &ic::TypeHistory {
        &self.types.get().expect("a function that records has them")[self.feedback[pc] as usize]
    }

    /// Instruction `pc` found numbers in the typed array `o`.
    #[inline]
    fn found_numbers(&self, exe: &Executor<'_>, pc: usize, o: JsObject<'_>) {
        let kind = &self.kinds[self.feedback[pc] as usize];
        if kind.get() == NO_KIND {
            kind.set(Scope::typed_array(o).map_or(NO_KIND, |(kind, _)| kind as u8));
        }
        if self.heat.is_made() {
            exe.views.keep(o, false);
        }
    }

    /// Instruction `pc` reads or writes a property of `o` that it takes some looking for.
    #[inline]
    fn found_other(&self, pc: usize, o: Value<'_>) {
        let kind = &self.kinds[self.feedback[pc] as usize];
        if kind.get() != PROXY_KIND && o.as_object().is_some_and(|o| Scope::proxy_of(o).is_some()) {
            kind.set(PROXY_KIND);
        }
    }

    /// The back-edge counter of the loop instruction `pc`.
    #[inline]
    fn loop_counter(&self, pc: usize) -> &Cell<u32> {
        &self.loops[self.feedback[pc] as usize]
    }

    /// The call feedback of the call instruction `pc`, when a tier wants it.
    #[inline]
    fn call_ic(&self, pc: usize) -> Option<&ic::CallIc> {
        let calls = self.calls.get()?;
        let pc = u32::try_from(pc).ok()?;
        calls.binary_search_by_key(&pc, |(at, _)| *at).ok().map(|i| &calls[i].1)
    }
}

#[repr(C)]
struct Loaded {
    /// First, as `Code::info` expects.
    info: FunctionInfo,
    // What a call reads comes together.
    /// Apart, as most functions of a page never run.
    prepared: Lent<Kept<ExecutionData>>,
    /// Its machine code, if that can call and be called without the executor.
    direct: Cell<Option<machine::Enter>>,
    extension: bool,
    constructs: bool,
    class_constructor: bool,
    derived: bool,
    generator: bool,
    asynchronous: bool,
    no_prototype: bool,
    /// It is to see an object as `this`, unless it does not look, as is known once its code is there.
    wraps_this: Cell<bool>,
    strict: bool,
    /// Its code was left for its first call.
    waits: bool,
    /// It does what a native function would: see [`twins`].
    twin: Cell<bool>,
    instance_size: Cell<u8>,
    base: u32,
    id: FuncId,
    /// Calls since the tier last looked at the function.
    calls: Cell<u32>,
    /// The tier's word (see `JitFunction::tier_word`).
    tier: Cell<u32>,
    /// Where it is in the text, from [`u32::MAX`] when that is not known.
    source: core::ops::Range<u32>,
    /// How to compile it, and to do so again after [`Loaded::forget`].
    deferred: Option<Arc<dyn j8bytecode::Deferred>>,
    function_shape: Cell<Option<ShapeKey>>,
    prototype_shape: Cell<Option<ShapeKey>>,
    this: Cell<usize>,
    /// Filled on the first call when the function's code was left for then (`deferred`).
    body: OnceCell<Box<Body>>,
    /// The `prototype` load of `new`, made on the first construction: most functions are never constructed.
    prototype: OnceCell<Box<ic::Ic>>,
    /// Shapes and code the tier's code for the function relies on.
    relied: OnceCell<Box<RefCell<Relied>>>,
}

// A page has tens of thousands of them.
const _: () = assert!(size_of::<Loaded>() <= 160);

#[derive(Default)]
pub(crate) struct Relied {
    pub(crate) shapes: Vec<ShapeKey>,
    pub(crate) codes: Vec<Code>,
    /// What it looks up in the prototypes.
    pub(crate) reaches: Vec<ic::Reach>,
}

/// Made once, as in a [`OnceCell`], but it can end before the cell does.
struct Lent<T>(UnsafeCell<Option<T>>);

impl<T> Lent<T> {
    const fn new() -> Self {
        Self(UnsafeCell::new(None))
    }

    #[inline]
    fn get(&self) -> Option<&T> {
        // SAFETY: it is only written where there is none, or nothing refers to it.
        unsafe { &*self.0.get() }.as_ref()
    }

    #[inline]
    fn get_or_init(&self, make: impl FnOnce() -> T) -> &T {
        if self.get().is_none() {
            let new = make();
            assert!(self.get().is_none(), "made while it was made");
            // SAFETY: there is none that anything could refer to.
            unsafe { *self.0.get() = Some(new) };
        }
        self.get().expect("just made")
    }

    /// # Safety
    /// Nothing refers to it.
    unsafe fn end(&self) {
        // SAFETY: the caller's.
        unsafe { *self.0.get() = None };
    }
}

impl<T> From<T> for Lent<T> {
    fn from(t: T) -> Self {
        Self(UnsafeCell::new(Some(t)))
    }
}

/// What a function runs, and what its code refers to by number.
struct Body {
    code: Lent<Arc<j8bytecode::Code>>,
    shapes: Box<[(usize, ShapeId, u32)]>,
    scope: Option<ShapeId>,
    /// `Constant::Function(n)` in `code` is the function `functions + n`.
    functions: Cell<u32>,
    /// The functions inside this one, when they were loaded by its first call.
    inner: Option<Code>,
}

impl Body {
    fn new(functions: u32, code: Arc<j8bytecode::Code>, scope: Option<&ScopeInfo>, table: &SegVec<ContextShape>) -> Self {
        let shapes = code
            .constants
            .iter()
            .enumerate()
            .filter_map(|(index, c)| {
                let Constant::Scope(info) = c else { return None };
                let shape = Loaded::shape(info);
                let slots = u32::try_from(shape.names.len()).expect("fewer than 2^32 slots");
                let id = ShapeId(u32::try_from(table.push(shape)).expect("fewer than 2^32 context shapes"));
                Some((index, id, slots))
            })
            .collect();
        Self { code: Lent::from(code), shapes, scope: scope.map(|s| Loaded::add_shape(table, s)), functions: Cell::new(functions), inner: None }
    }
}

impl Loaded {
    #[inline]
    fn body(&self) -> &Body {
        self.body.get().expect("a function is compiled before it runs")
    }

    fn script(&self) -> Option<&Arc<source::Script>> {
        self.unit().map(|u| &unsafe { u.get::<Unit<'_>>() }.script)
    }

    fn unit(&self) -> Option<Code> {
        self.info.script()
    }

    fn note_instance(&self, o: JsObject<'_>) {
        self.instance_size.set(u8::try_from(o.props().len()).unwrap_or(u8::MAX));
    }

    fn code(&self) -> Code {
        unsafe { Code::from_id(self.this.get()) }
    }

    /// `base` is the script's first function, `functions` the one `Constant::Function(0)` stands for.
    fn new(base: u32, functions: u32, id: FuncId, func: j8bytecode::Function, table: &SegVec<ContextShape>) -> Self {
        let body = OnceCell::new();
        let waits = func.waits();
        if !waits {
            _ = body.set(Box::new(Body::new(functions, func.code, func.scope.as_deref(), table)));
        }
        let extension = func.scope.as_ref().is_some_and(|s| s.has_extension);
        let k = func.kind;
        use FunctionKind as F;
        let generator = matches!(
            k,
            F::GeneratorFunction | F::AsyncGeneratorFunction | F::ConciseGeneratorMethod | F::StaticConciseGeneratorMethod | F::AsyncConciseGeneratorMethod | F::StaticAsyncConciseGeneratorMethod
        );
        let asynchronous = matches!(
            k,
            F::AsyncFunction
                | F::AsyncArrowFunction
                | F::AsyncConciseMethod
                | F::StaticAsyncConciseMethod
                | F::AsyncGeneratorFunction
                | F::AsyncConciseGeneratorMethod
                | F::StaticAsyncConciseGeneratorMethod
        );
        let class_constructor = matches!(k, F::BaseConstructor | F::DerivedConstructor | F::DefaultBaseConstructor | F::DefaultDerivedConstructor);
        let derived = matches!(k, F::DerivedConstructor | F::DefaultDerivedConstructor);
        let normal = matches!(k, F::NormalFunction);
        Self {
            base,
            id,
            prepared: Lent::new(),
            direct: Cell::new(None),
            info: FunctionInfo::new(&func.name, func.length),
            function_shape: Cell::new(None),
            prototype_shape: Cell::new(None),
            this: Cell::new(0),
            body,
            extension,
            constructs: !generator && !asynchronous && (normal || matches!(k, F::BaseConstructor | F::DefaultBaseConstructor)),
            class_constructor,
            derived,
            generator,
            asynchronous,
            no_prototype: !normal && !generator,
            wraps_this: Cell::new(!func.strict && !matches!(k, F::ArrowFunction | F::AsyncArrowFunction)),
            instance_size: Cell::new(0),
            prototype: OnceCell::new(),
            calls: Cell::new(0),
            tier: Cell::new(0),
            relied: OnceCell::new(),
            strict: func.strict,
            waits,
            twin: Cell::new(false),
            source: func.source.unwrap_or(u32::MAX..u32::MAX),
            deferred: func.deferred,
        }
    }

    #[inline]
    fn shared_bytecode(&self) -> Arc<j8bytecode::Code> {
        Arc::clone(self.body().code.get().expect("a function has its code while it runs"))
    }

    #[inline]
    fn bytecode(&self) -> &j8bytecode::Code {
        self.body().code.get().expect("a function has its code while it runs")
    }

    /// The register with `this`.
    const THIS: u16 = 1;

    /// Lets go of what the function can be given again when it runs next, or goes on as a generator: the code will be the same. Not of what others may ask it for by number: the functions in it and its scopes.
    ///
    /// # Safety
    /// Nothing refers to it, so it does not run.
    unsafe fn forget(&self) {
        // SAFETY: the caller's.
        unsafe { self.prepared.end() };
        let Some(deferred) = &self.deferred else { return };
        if let Some(body) = self.body.get() {
            // SAFETY: the caller's.
            unsafe { body.code.end() };
        }
        deferred.forget();
    }

    #[inline]
    fn prepared(&self) -> &ExecutionData {
        match self.prepared.get() {
            Some(prepared) => prepared,
            None => self.prepare(),
        }
    }

    /// See [`Nature`]. Only a function that is prepared knows.
    fn nature(&self) -> Nature {
        Nature { wraps_this: self.wraps_this.get(), derived: self.derived }
    }

    #[cold]
    #[inline(never)]
    fn prepare(&self) -> &ExecutionData {
        self.prepared.get_or_init(|| {
            let code = self.body().code.get().expect("a function has its code while it runs");
            if self.wraps_this.get() && !code.insns.iter().any(|w| w.names(Self::THIS)) {
                self.wraps_this.set(false);
            }
            ExecutionData::new(code).into()
        })
    }

    #[inline]
    fn scope_shape(&self, k: usize) -> Option<(ShapeId, u32)> {
        let found = self.body().shapes.binary_search_by_key(&k, |&(key, _, _)| key).ok()?;
        let (_, shape, slots) = self.body().shapes[found];
        Some((shape, slots))
    }

    #[inline]
    fn block_context<'scope>(&self, a: &Scope<'scope, '_>, k: usize, parent: Option<JsEnv<'scope>>) -> Value<'scope> {
        let (shape, n) = self.scope_shape(k).map_or((None, 0), |(s, n)| (Some(s), n as usize));
        Value::context(Env::context(a.mc, n, Value::Undefined, parent, shape, None).alloc(a.mc))
    }

    fn add_shape(table: &SegVec<ContextShape>, s: &ScopeInfo) -> ShapeId {
        ShapeId(u32::try_from(table.push(Self::shape(s))).expect("fewer than 2^32 context shapes"))
    }

    fn shape(s: &ScopeInfo) -> ContextShape {
        let kind = match s.scope_type {
            Some(ScopeType::FunctionScope) | None => ContextKind::Function,
            Some(ScopeType::CatchScope) => ContextKind::Catch,
            Some(ScopeType::WithScope) => ContextKind::With,
            Some(ScopeType::ScriptScope) => ContextKind::Script,
            Some(ScopeType::EvalScope) => ContextKind::Eval,
            Some(ScopeType::ModuleScope) => ContextKind::Module,
            Some(_) => ContextKind::Block,
        };
        let names = s
            .variables
            .iter()
            .map(|v| ContextName {
                name: (&*v.name).into(),
                constant: v.mode == j8bytecode::VariableMode::Const,
                lexical: matches!(v.mode, j8bytecode::VariableMode::Let | j8bytecode::VariableMode::Const) && v.role != j8bytecode::VariableRole::FunctionName,
                parameter: match v.role {
                    j8bytecode::VariableRole::Parameter(p) => Some(p),
                    _ => None,
                },
                function_name: v.role == j8bytecode::VariableRole::FunctionName,
            })
            .collect();
        ContextShape { kind, names }
    }
}

/// What to collect.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Collecting {
    /// What the heap's policy asks for, if anything.
    Due,
    All,
    /// Everything, and keep nothing free for what comes next.
    Shrink,
    /// Everything, while native functions wait that hold values, or before it is due.
    Beneath,
}

/// A running function. Its registers are `regs[base..top]`: `r0` the callee, `r1` the receiver, then the parameters,
/// locals and temporaries. A call's window is the caller's topmost live registers, so the callee's `base` is the
/// window's first register (Discussion #153, 5b).
#[derive(Clone, Copy, Collect)]
#[repr(C)]
struct Frame {
    loaded: LoadedRef,
    func: FuncId,
    construct: bool,
    /// The frame's header in `State::side`: new.target (the generator object when resumed), the constructed `this`
    /// (the hole when not constructing), then the arguments when the function keeps them.
    side: usize,
    argc: usize,
    /// How many registers there are.
    registers: usize,
    /// The register the result goes to, from the caller's `base`; of no meaning for the bottom frame.
    ret: usize,
    /// The next instruction.
    pc: usize,
    /// The instruction running.
    insn: usize,
    base: usize,
    /// What there is of all this so far, one of [`Frame::SLOW`] and those after it, or how to find out: see [`MachineCtx::settle`]. Nobody but machine
    /// code has a frame that is not complete.
    note: u64,
}

#[derive(Clone, Copy, Collect)]
struct LoadedRef(Code);

impl From<&Loaded> for LoadedRef {
    fn from(l: &Loaded) -> Self {
        Self(l.code())
    }
}

impl LoadedRef {
    unsafe fn get<'e>(self) -> &'e Loaded {
        unsafe { self.0.get() }
    }
}

j8framework::paragc::brand!(LoadedBrand = for<'heap, 'scope> Loaded);

// SAFETY: `Loaded` is only mutated or lazily prepared on its owning isolate thread;
// cross-thread `Sync` access happens only while execution is paused at a GC safepoint for tracing/relocation.
unsafe impl Send for Loaded {}

unsafe impl Sync for Loaded {}

unsafe impl j8framework::Trace for Loaded {
    fn trace(&self, t: &mut j8framework::Tracer<'_>) {
        if let Some(prepared) = self.prepared.get() {
            prepared.ics.iter().for_each(|ic| ic.trace_keys(t));
            prepared.globals.iter().for_each(|ic| ic.trace_keys(t));
            prepared.literals.get().into_iter().flatten().filter_map(Cell::get).for_each(|k| k.trace(t));
            prepared.strings.iter().for_each(|s| s.trace(t));
            prepared.heat.trace_kept(t);
            prepared.literal_texts.get().into_iter().flatten().flatten().for_each(|s| s.trace(t));
        }
        if let Some(prototype) = self.prototype.get() {
            prototype.trace_keys(t);
        }
        let cells = [&self.function_shape, &self.prototype_shape].into_iter();
        cells.filter_map(Cell::get).for_each(|k| k.trace(t));
        if let Some(u) = self.unit() {
            u.trace(t);
        }
        if let Some(inner) = self.body.get().and_then(|b| b.inner) {
            inner.trace(t);
        }
        if let Some(relied) = self.relied.get() {
            let relied = relied.borrow();
            relied.shapes.iter().for_each(|k| k.trace(t));
            relied.codes.iter().for_each(|c| c.trace(t));
        }
    }

    fn relocate(&mut self, t: &mut j8framework::Tracer<'_>) {
        self.trace(t);
    }
}

#[repr(C)]
struct Unit<'scope> {
    /// First, as `FunctionInfo::script` expects.
    info: ScriptInfo<'scope>,
    codes: Box<[Code]>,
    script: Arc<source::Script>,
}

unsafe impl j8framework::Trace for Unit<'_> {
    fn trace(&self, t: &mut j8framework::Tracer<'_>) {
        self.info.object_proto.trace(t);
        self.info.global.trace(t);
        self.codes.iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut j8framework::Tracer<'_>) {
        self.info.object_proto.relocate(t);
        self.info.global.relocate(t);
        self.codes.iter_mut().for_each(|c| c.relocate(t));
    }
}

impl Frame {
    const NEW_TARGET: usize = 0;
    const THIS: usize = 1;
    const ARGS: usize = 2;
    /// In place of `side`, for the many calls whose header says nothing: past the end of any stack.
    /// The values of `note`. Machine code asks the executor to return from the function: there is more to it than going back to machine code that called.
    const SLOW: u64 = 0;
    /// All is there, and so it is of the frames below.
    const PLAIN: u64 = 1;
    /// In the lowest bits: a frame that machine code opened, but `base` is only where it starts in the registers of the frame below, whose call is above
    /// [`Self::OVER_SHIFT`], and neither `pc` nor `insn` is there. Those below may not be complete.
    const OVER: u64 = 2;
    const OVER_SHIFT: u32 = 3;
    /// With this in the lowest bits, it is the last of the frames of merged functions, of which nothing is written: above them is how many there are, and
    /// above [`Self::SITE_SHIFT`] the number of the last one's [`machine::Site`]. Any other is the address of the [`machine::Direct`] that made the call.
    const MERGED: u64 = 4;
    const KINDS: u64 = 7;
    const SITE_SHIFT: u32 = 8;
    const NO_HEADER: usize = i32::MAX as usize;
    /// The place of a frame with debug assertions as long as only the machine code that runs in it knows better: whoever goes on from there finds out.
    const NOWHERE: usize = 0x7FFF_FFF0;
    /// `pc` and `insn` of a frame whose machine code is just entered.
    const ENTERED: [usize; 2] = if cfg!(debug_assertions) { [Self::NOWHERE; 2] } else { [1, 0] };

    fn top(&self) -> usize {
        self.base + self.registers
    }

    /// The `note` of a frame without a header where all is there: what a constructor returns is still to be looked at.
    const fn noted(construct: bool) -> u64 {
        if construct { Self::SLOW } else { Self::PLAIN }
    }

    /// Whether it runs a constructor whose parent makes the object. Such a one has `new.target` where its `this` will be until its first instruction ran.
    fn is_derived(&self) -> bool {
        // SAFETY: a frame's code lives as long as the frame.
        unsafe { self.loaded.get() }.derived
    }

    /// A constructor without a header has the object that it fills in its second register. It does not ask for this unless it is a derived one.
    fn new_target<'scope>(&self, side: &[Value<'scope>], regs: &[Value<'scope>]) -> Value<'scope> {
        if self.construct && self.side == Self::NO_HEADER {
            return regs[self.base + usize::from(self.is_derived())];
        }
        side.get(self.side + Self::NEW_TARGET).copied().unwrap_or(Value::Undefined)
    }

    fn constructed<'scope>(&self, side: &[Value<'scope>], regs: &[Value<'scope>]) -> Value<'scope> {
        if self.construct && self.side == Self::NO_HEADER {
            return if self.is_derived() { Value::Uninit } else { regs[self.base + 1] };
        }
        side.get(self.side + Self::THIS).copied().unwrap_or(Value::Uninit)
    }

    /// The arguments that [`Op::ArgumentsLength`] is about, given its number.
    fn given<'s, 'scope>(&self, side: &'s [Value<'scope>], from: i32) -> &'s [Value<'scope>] {
        let start = self.side.saturating_add(Self::ARGS);
        side.get(start + usize::try_from(from).unwrap_or(0)..start + self.argc).unwrap_or(&[])
    }

    /// The one of `given` for a key, if there is one.
    fn given_at<'scope>(given: &[Value<'scope>], key: Value<'scope>) -> Option<Value<'scope>> {
        let i = key.as_number()?;
        let at = i as usize;
        given.get(at).filter(|_| at as f64 == i).copied()
    }

    fn args<'scope>(&self, side: &[Value<'scope>]) -> Vec<Value<'scope>> {
        side.get(self.side + Self::ARGS..).unwrap_or(&[]).to_vec()
    }

    /// The closure running: `r0` until the function overwrites it, so read it before.
    fn closure<'scope>(&self, regs: &[Value<'scope>]) -> Value<'scope> {
        regs[self.base]
    }
}

#[derive(Collect, Default)]
#[collect(no_drop)]
struct State<'scope> {
    regs: Vec<Value<'scope>>,
    /// The frames' headers: see `Frame::side`.
    side: Vec<Value<'scope>>,
    frames: Vec<Frame>,
    message: Value<'scope>,
    outer: usize,
}

impl<'scope> State<'scope> {
    #[inline]
    fn level(&self) -> usize {
        self.outer + self.frames.len()
    }

    #[inline]
    fn f(&self) -> &Frame {
        self.frames.last().expect("a running frame")
    }

    #[inline]
    fn f_mut(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("a running frame")
    }

    /// Register `r` as the `ret` of a frame that the running one is to have above it.
    fn result(&self, r: usize) -> usize {
        self.frames.last().map_or(r, |f| r.wrapping_sub(f.base))
    }

    /// Pops the running frame; false when it was the bottom one.
    #[inline]
    fn pop_frame(&mut self) -> Option<Frame> {
        let done = self.frames.pop()?;
        self.side.truncate(done.side);
        let top = self.frames.last()?.top();
        if self.regs.len() < top {
            self.regs.resize(top, Value::Undefined);
        } else {
            self.regs.truncate(top);
        }
        Some(done)
    }

    /// Has the running frame give `v` to the one that called it, as [`Self::returned`]. False, and nothing done, if that is not all there is to it.
    #[expect(clippy::inline_always, reason = "see `Executor::step_short`")]
    #[inline(always)]
    fn return_short(&mut self, v: Value<'scope>) -> bool {
        let [.., caller, done] = &self.frames[..] else { return false };
        let (top, to) = (caller.top(), caller.base.wrapping_add(done.ret));
        if done.construct || self.regs.capacity() < top {
            return false;
        }
        let side = done.side;
        self.frames.truncate(self.frames.len() - 1);
        self.side.truncate(side);
        // SAFETY: there is room for so many.
        unsafe { fill(&mut self.regs, top) };
        self.regs[to] = v;
        true
    }

    fn returned(&mut self, v: Value<'scope>) -> Flow<'scope> {
        match self.pop_frame() {
            Some(done) => {
                let to = self.f().base.wrapping_add(done.ret);
                self.regs[to] = v;
                Flow::Turn
            }
            None => Flow::Done(Outcome::Return(v)),
        }
    }
}

/// Makes `regs` `len` long, the new ones undefined.
///
/// # Safety
/// The vector has room for them: unlike `resize` this calls nothing.
#[inline]
unsafe fn fill(regs: &mut Vec<Value<'_>>, len: usize) {
    debug_assert!(len <= regs.capacity(), "room for the registers");
    const AT_ONCE: usize = 4;
    let mut i = regs.len();
    let to = regs.as_mut_ptr();
    // Some more than asked for, if there is room.
    if regs.capacity() >= len + AT_ONCE {
        while i < len {
            // SAFETY: it is in the vector's memory.
            unsafe { to.add(i).cast::<[Value<'_>; AT_ONCE]>().write([Value::Undefined; AT_ONCE]) };
            i += AT_ONCE;
        }
    }
    while i < len {
        // SAFETY: the caller says that it is in the vector's memory.
        unsafe { to.add(i).write(Value::Undefined) };
        i += 1;
    }
    // SAFETY: all are written now, and values need no drop.
    unsafe { regs.set_len(len) };
}

/// # Safety
/// The vector has room for it: unlike `push` this calls nothing.
#[inline]
unsafe fn put<T>(all: &mut Vec<T>, v: T) {
    debug_assert!(all.len() < all.capacity(), "room for one more");
    // SAFETY: the caller says that it is in the vector's memory, and it is written before it counts.
    unsafe {
        all.as_mut_ptr().add(all.len()).write(v);
        all.set_len(all.len() + 1);
    }
}

enum Outcome<'scope> {
    Return(Value<'scope>),
    Paused(Box<State<'scope>>),
}

impl<'scope> Outcome<'scope> {
    fn returned(self) -> Value<'scope> {
        match self {
            Outcome::Return(v) => v,
            Outcome::Paused(_) => unreachable!("only the outermost execution pauses"),
        }
    }
}

#[derive(Clone, Copy)]
enum Opening<'scope> {
    Call,
    Construct(Value<'scope>),
    Resume(JsObject<'scope>),
}

#[derive(Clone, Copy)]
enum Args<'a, 'scope> {
    Values(&'a [Value<'scope>]),
    Regs { first: usize, count: usize },
}

impl<'scope> Args<'_, 'scope> {
    fn len(self) -> usize {
        match self {
            Args::Values(v) => v.len(),
            Args::Regs { count, .. } => count,
        }
    }

    fn get(self, regs: &[Value<'scope>], i: usize) -> Value<'scope> {
        match self {
            Args::Values(v) => v.get(i).copied().unwrap_or_default(),
            Args::Regs { first, count } if i < count => regs[first + i],
            Args::Regs { .. } => Value::Undefined,
        }
    }
}

enum CallStep<'scope> {
    Closure(Closure<'scope>),
    Resolver,
    Proxy,
    NativeClosure(j8framework::ClosureFn),
    Native(j8framework::Native),
    Forward(j8framework::Native),
    Bound(Value<'scope>, Value<'scope>, Vec<Value<'scope>>),
}

enum Argv<'a, 'scope> {
    Same(Args<'a, 'scope>),
    Owned(Vec<Value<'scope>>),
}

impl<'scope> Argv<'_, 'scope> {
    fn slice<'r>(&'r self, regs: &'r [Value<'scope>]) -> &'r [Value<'scope>] {
        match self {
            Argv::Same(Args::Values(v)) => v,
            Argv::Same(Args::Regs { first, count }) => &regs[*first..*first + *count],
            Argv::Owned(v) => v,
        }
    }

    fn args(&self) -> Args<'_, 'scope> {
        match self {
            Argv::Same(a) => *a,
            Argv::Owned(v) => Args::Values(v),
        }
    }
}

enum Callee<'a, 'scope> {
    Closure { closure: Closure<'scope>, callee: Value<'scope>, this: Value<'scope>, args: Argv<'a, 'scope> },
    Done(Value<'scope>),
}

enum Resumed<'scope> {
    Step(Step<'scope>),
    Frame(State<'scope>, usize),
}

enum Prepared<'scope> {
    Frame(Frame),
    Done(Value<'scope>),
}

/// What an execution may still run, in bytecode instructions.
struct Budget<'s> {
    /// What is left until the next check; below zero when more ran, which the next grant pays first.
    tick: isize,
    /// What was granted so far: less `tick`, it is what was used.
    granted: isize,
    /// What is left to grant.
    left: Option<usize>,
    /// What the meter was told was used.
    opened: usize,
    stop: &'s j8framework::Termination,
    terminated: bool,
    interrupted: bool,
}

impl<'s> Budget<'s> {
    fn new(stop: &'s j8framework::Termination, left: Option<usize>) -> Self {
        let mut budget = Self { tick: 0, granted: 0, left, opened: 0, stop, terminated: false, interrupted: false };
        // Short executions, as of a generator between two values, never come to a check: without this they would have nothing left for calls.
        if !stop.is_set() {
            budget.grant();
        }
        budget
    }

    fn remaining(&self) -> Option<usize> {
        self.left.map(|l| l + usize::try_from(self.tick).unwrap_or(0))
    }

    /// Pays from what is left to grant for what ran beyond the last grant. An execution that ended before a check would else hand all of it
    /// to the next one, which ends before a check as well, and so on, each without anything left for calls.
    fn settle(&mut self) {
        if let (Some(l), true) = (&mut self.left, self.tick < 0) {
            let take = self.tick.unsigned_abs().min(*l);
            *l -= take;
            self.tick = self.tick.saturating_add_unsigned(take);
            self.granted = self.granted.saturating_add_unsigned(take);
        }
    }

    /// What ran and no budget has paid for.
    fn unpaid(&self) -> usize {
        usize::try_from(if self.left.is_some() { -self.tick } else { self.granted - self.tick }).unwrap_or(0)
    }

    fn charge(&mut self, n: usize) {
        self.tick = self.tick.saturating_sub_unsigned(n);
    }

    fn refill(&mut self) -> bool {
        if self.stop.is_set() {
            self.terminated = self.stop.observe();
            self.interrupted = !self.terminated;
            return true;
        }
        self.grant()
    }

    /// Take the next steps from the budget whatever the stop flags say; true when none are left.
    fn grant(&mut self) -> bool {
        if self.tick > 0 {
            return false;
        }
        let mut take = CHECK_STEPS.saturating_add(self.tick.unsigned_abs());
        if let Some(l) = &mut self.left {
            take = take.min(*l);
            *l -= take;
        }
        self.tick = self.tick.saturating_add_unsigned(take);
        self.granted = self.granted.saturating_add_unsigned(take);
        self.tick <= 0
    }

    /// Check the stop flags at the next poll instead of after the steps left in this slice, when a collection or a
    /// termination waits (`is_urgent`): a native call that made a big buffer may have made a collection due, and the
    /// next allocation may need it. The steps left go back to the budget.
    #[inline]
    fn poll_soon(&mut self) -> bool {
        if !self.stop.is_urgent() {
            return false;
        }
        if let Ok(unused) = usize::try_from(self.tick) {
            if let Some(l) = &mut self.left {
                *l += unused;
            }
            self.granted -= self.tick;
            self.tick = 0;
        }
        true
    }

    #[inline]
    fn spent(&mut self) -> bool {
        self.tick <= 0 && self.refill()
    }
}

struct Running {
    state: NonNull<()>,
    /// See `Mutation::set_owner`.
    owner: u16,
    outer: Option<NonNull<Running>>,
}

#[derive(Default)]
struct Active(Cell<Option<NonNull<Running>>>);

unsafe impl Send for Active {}

impl Executor<'_> {
    pub(crate) fn is_running(&self) -> bool {
        self.active.0.get().is_some()
    }
}

/// Sanderling: maximum approximate AST memory retained across script turns so async callbacks
/// (Promises, XHRs, timers) can emit bytecode from Tree 0 without re-parsing JS source text.
/// Dropped immediately on full GC, `shrink()`, memory pressure, or `Executor` drop.
const MAX_RETAINED_TREE_BYTES: usize = 64 << 20;

/// Sanderling: approximate oxc AST bytes per source byte (see `arena_for` in `j8compiler`)
/// with a floor for small scripts so tiny inline scripts cannot accumulate unboundedly.
const TREE_BYTES_PER_SOURCE_BYTE: usize = 8;
const MIN_RETAINED_TREE_BYTES: usize = 4 << 10;

struct FreshTree {
    main: FuncId,
    deferred: Arc<dyn j8bytecode::Deferred>,
    estimated_bytes: usize,
}

#[derive(Default)]
struct FreshTrees {
    /// Scripts whose top-level `main` has not run yet (never evicted before first execution).
    pending: Vec<FreshTree>,
    /// Scripts whose `main` has already run, retained in FIFO order up to [`MAX_RETAINED_TREE_BYTES`].
    retained: VecDeque<FreshTree>,
    retained_bytes: usize,
}

impl FreshTrees {
    fn estimate_bytes(text_len: usize) -> usize {
        text_len.saturating_mul(TREE_BYTES_PER_SOURCE_BYTE).max(MIN_RETAINED_TREE_BYTES)
    }

    fn push_pending(&mut self, main: FuncId, deferred: Arc<dyn j8bytecode::Deferred>, text_len: usize) {
        self.pending.push(FreshTree {
            main,
            deferred,
            estimated_bytes: Self::estimate_bytes(text_len),
        });
    }

    /// Moves `entry` into the bounded FIFO retention queue and appends any evicted entries
    /// (plus `entry` itself if it alone exceeds the budget) to `to_release`.
    fn retain_or_evict(&mut self, entry: FreshTree, to_release: &mut Vec<Arc<dyn j8bytecode::Deferred>>) {
        if entry.estimated_bytes > MAX_RETAINED_TREE_BYTES {
            to_release.push(entry.deferred);
            return;
        }
        // Sanderling: if the same script (`Shared` / `Stub`) is already retained (e.g. reloaded
        // in the same runtime), refresh its FIFO position without double-counting its AST bytes.
        let addr = Arc::as_ptr(&entry.deferred).cast::<()>();
        if let Some(pos) = self.retained.iter().position(|e| Arc::as_ptr(&e.deferred).cast::<()>() == addr) {
            if let Some(existing) = self.retained.remove(pos) {
                self.retained.push_back(existing);
            }
            return;
        }
        self.retained_bytes = self.retained_bytes.saturating_add(entry.estimated_bytes);
        self.retained.push_back(entry);
        while self.retained_bytes > MAX_RETAINED_TREE_BYTES {
            let Some(oldest) = self.retained.pop_front() else {
                self.retained_bytes = 0;
                break;
            };
            self.retained_bytes = self.retained_bytes.saturating_sub(oldest.estimated_bytes);
            to_release.push(oldest.deferred);
        }
    }

    fn take_retained(&mut self, to_release: &mut Vec<Arc<dyn j8bytecode::Deferred>>) {
        self.retained_bytes = 0;
        to_release.extend(self.retained.drain(..).map(|e| e.deferred));
    }
}

impl Drop for FreshTrees {
    fn drop(&mut self) {
        // Sanderling: ensure any retained ASTs are released when the executor is dropped,
        // even if a script cache (`Scripts` / `SharedScript`) still holds `Arc<Stub>`.
        self.retained_bytes = 0;
        for entry in self.retained.drain(..) {
            entry.deferred.release();
        }
        for entry in self.pending.drain(..) {
            entry.deferred.release();
        }
    }
}

#[derive(Default)]
pub struct Executor<'p> {
    code: SegVec<(j8framework::Weak<'p, LoadedBrand>, Code)>,
    depth: Cell<usize>,
    /// What ran outside the budget of the running execution (machine code, the executions native functions start) and
    /// is still to be charged to it.
    owed: Cell<usize>,
    /// See [`Executor::refuse`].
    refused: Cell<Option<(ErrorKind, &'static str)>>,
    /// See [`Executor::drop_done`]. Not in `State`, which is moved for each value of a generator.
    looked: Cell<tails::Looked>,
    /// Set by an embedder whose objects refer to others from memory of its own, which the heap is not told about when it is written. A collection of
    /// the young objects only would miss those that old objects refer to that way, so every collection is a full one.
    pub unseen_writes: Cell<bool>,
    module_of: RefCell<alloc::collections::BTreeMap<u32, u32>>,
    script_files: RefCell<alloc::collections::BTreeMap<u32, alloc::string::String>>,
    cache: Option<Arc<CodeCache>>,
    context_shapes: SegVec<ContextShape>,
    with_shape: Cell<Option<ShapeId>>,
    spare_frames: RefCell<Vec<Vec<Frame>>>,
    /// Executions with nothing in them, for the next calls from native functions: a sort makes thousands.
    #[expect(clippy::vec_box, reason = "what is taken out is the box")]
    spare_states: RefCell<Vec<Box<State<'static>>>>,
    /// What calls callbacks, for the next native functions that have some.
    spare_callbacks: machine::callback::Spare,
    active: Active,
    lookups: lookups::Lookups,
    scopes: scopes::Scopes,
    bindings: bindings::Bindings,
    /// How to enter machine code, once there is some.
    launcher: Cell<Option<&'static machine::Launcher>>,
    views: Box<j8framework::Views>,
    interrupts: interrupt::Interrupts<'p>,
    /// The scripts that made others by `eval`, if the embedder has an import hook.
    origins: RefCell<alloc::collections::BTreeMap<u32, u32>>,
    evals: RefCell<evals::Evals>,
    /// Scripts with functions left for their first call: pending first execution or retained
    /// under [`MAX_RETAINED_TREE_BYTES`] across async turns until GC / shrink.
    fresh: RefCell<FreshTrees>,
    /// How an embedder that loads modules itself takes part in them.
    pub module_hooks: Cell<ModuleHooks>,
    /// What an embedder without an event loop runs when it asks for an interrupt.
    pub interrupt_hook: Cell<Option<fn(&mut Scope<'_, '_>)>>,
    /// How to find what native functions hold that wait for a script. It gets a way to tell the collector's memory from other. Without it no collection
    /// runs beneath them.
    pub held_words: Cell<Option<HeldWords>>,
    debug: Option<Box<debug::Debug<'p>>>,
    raw: Cell<usize>,
    deferred: Cell<bool>,
    safe_next: Cell<bool>,
    collectible: Cell<bool>,
    resolving: Cell<bool>,
    roots: RefCell<Option<j8framework::ScopeGlobal<'p, RootsBrand>>>,
    tier: Option<Box<dyn Tier + Send>>,
    wasm_tier: Option<Box<dyn Tier + Send>>,
    /// The calls and back edges after which `wasm_tier` compiles a function of JavaScript.
    machine_threshold: machine::Threshold,
    /// How many times more a function has to get hot before any is compiled (see `Tier::patience`).
    patience: Cell<u32>,
    callees: machine::Callees,
    meter: Option<meter::Metering<'p>>,
}

#[derive(Collect)]
#[collect(no_drop)]
struct RootCells<'scope>(Box<[j8framework::ValueCell<'scope>]>);

j8framework::paragc::brand!(RootsBrand = for<'heap, 'scope> RootCells<'scope>);

#[derive(Collect)]
#[collect(no_drop)]
struct FrameCodes(Box<[Code]>);

j8framework::paragc::brand!(FrameCodesBrand = for<'heap, 'scope> FrameCodes);

/// How many arguments functions that are bound again and again may gather: each step copies them.
const MOST_BOUND: usize = 1 << 20;

const MIN_ROOT_CELLS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Halt {
    Go,
    Pause,
    Collected,
}

/// See [`Executor::held_words`].
pub type HeldWords = fn(&dyn Fn(usize) -> bool) -> Option<j8framework::paragc::Words>;

pub struct RawFrame<'e> {
    raw: &'e Cell<usize>,
    deferred: &'e Cell<bool>,
    stop: &'e j8framework::Termination,
}

impl Drop for RawFrame<'_> {
    fn drop(&mut self) {
        self.raw.set(self.raw.get() - 1);
        if self.deferred.take() {
            self.stop.request_collect();
        }
    }
}

const _: () = {
    const fn send<T: Send>() {}
    send::<Executor<'_>>();
};

enum Flow<'scope> {
    /// The next instruction of the same frame.
    Next,
    /// Another frame runs, or the code may have moved: reload it.
    Frame,
    /// A call or a return went to another frame.
    Turn,
    /// The budget ran out: pause the execution.
    Pause,
    Done(Outcome<'scope>),
}

impl Executor<'_> {
    #[must_use]
    pub fn with_tier(mut self, tier: impl Tier + Send + 'static) -> Self {
        self.tier = Some(Box::new(tier));
        self
    }

    /// The executor that runs a native.
    pub(crate) fn running<'x>(invoke: &'x dyn Invoke<'_>) -> Option<&'x Executor<'x>> {
        let e = invoke.find(TypeId::of::<ExecutorBrand>())?;
        // SAFETY: only `Executor::find` knows the brand and gives the executor, borrowed for `'x`; what it holds outlives that.
        Some(unsafe { e.cast().as_ref() })
    }

    /// Has `tier` compile WebAssembly, and JavaScript to code that runs on the interpreter's frames ([`Tier::script`]): JavaScript records nothing for it.
    #[must_use]
    pub fn with_wasm_tier(mut self, tier: impl Tier + Send + 'static) -> Self {
        self.machine_threshold = machine::Threshold(tier.threshold().max(1));
        self.patience = Cell::new(tier.patience());
        self.wasm_tier = Some(Box::new(tier));
        self
    }

    /// The tier for WebAssembly.
    pub(crate) fn wasm_tier(&self) -> Option<&dyn Tier> {
        self.wasm_tier.as_ref().or(self.tier.as_ref()).map(|t| &**t as &dyn Tier)
    }

    pub(crate) fn tier(&self) -> Option<&dyn Tier> {
        self.tier.as_deref().map(|t| t as &dyn Tier)
    }

    #[must_use]
    pub fn with_cache(mut self, cache: Arc<CodeCache>) -> Self {
        self.cache = Some(cache);
        self
    }

    fn within(a: &Scope<'_, '_>, level: usize) -> Result<usize, Error> {
        if level >= STACK_LIMIT {
            return Err(a.throw(ErrorKind::Range, "Maximum call stack size exceeded"));
        }
        Ok(level)
    }

    fn deeper(&self, a: &Scope<'_, '_>) -> Result<usize, Error> {
        Self::within(a, self.depth.get() + 1)
    }

    pub fn at_depth(&self, level: usize) -> Depth<'_> {
        Depth { cell: &self.depth, saved: self.depth.replace(level) }
    }

    fn deep<R>(&self, level: usize, f: impl FnOnce() -> R) -> R {
        let _depth = self.at_depth(level);
        f()
    }

    fn native_at<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, level: usize, new_target: Value<'scope>, f: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> R {
        self.native_in(a, level, new_target, false, f)
    }

    /// Run a native; `collectible` when it is called straight from the interpreter's dispatch, which keeps nothing in Rust past the call, so that the
    /// native may collect from inside (see [`Invoke::collect`]).
    #[inline]
    fn native_in<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, level: usize, new_target: Value<'scope>, collectible: bool, f: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> R {
        let _depth = self.at_depth(level);
        let outer = core::mem::replace(&mut a.new_target, new_target);
        // Only a value that a collection may move has to be kept where that finds it.
        let kept = outer != Value::Undefined;
        if kept {
            a.handles.push(outer);
        }
        let was = self.collectible.replace(collectible);
        let r = f(a);
        self.collectible.set(was);
        a.new_target = if kept { a.handles.pop().unwrap_or_default() } else { Value::Undefined };
        r
    }

    pub fn load(&self, mc: &j8framework::Mutation<'_>, unit: CodeUnit, file: &str, text: ScriptText) -> FuncId {
        let base = self.next_function();
        let waiting = unit.functions.iter().find(|f| f.waits()).and_then(|f| f.deferred.clone());
        let shelf = self.wasm_tier.as_ref().and_then(|t| t.shelf(file, &text));
        let text_len = text.len();
        self.load_functions(mc, base, base, unit.functions, Arc::new(source::Script::new(text, shelf)));
        let main = FuncId(base + CodeUnit::MAIN);
        if let Some(deferred) = waiting {
            self.fresh.borrow_mut().push_pending(main, deferred, text_len);
        }
        main
    }

    /// Sanderling: moves finished scripts from `pending` into the bounded 64 MiB AST retention
    /// queue (`FreshTrees::retained`), evicting oldest retained trees FIFO when over budget and
    /// immediately releasing trees of scripts collected before ever running.
    fn forget_trees(&self) {
        let mut to_release = Vec::new();
        {
            let mut fresh = self.fresh.borrow_mut();
            let pending = core::mem::take(&mut fresh.pending);
            for entry in pending {
                match self.live_function(entry.main) {
                    Some(loaded) if loaded.prepared.get().is_none() => fresh.pending.push(entry),
                    Some(_) => fresh.retain_or_evict(entry, &mut to_release),
                    // Never ran and already collected: drop Tree 0 right away.
                    None => to_release.push(entry.deferred),
                }
            }
        }
        for deferred in to_release {
            deferred.release();
        }
    }

    /// Sanderling: drops all retained parsed ASTs (and optionally prunes dead pending entries)
    /// on full GC, `shrink()`, memory pressure, or `forget_code()`.
    fn release_retained_trees(&self, prune_dead_pending: bool) {
        let mut to_release = Vec::new();
        {
            let mut fresh = self.fresh.borrow_mut();
            fresh.take_retained(&mut to_release);
            if prune_dead_pending && !fresh.pending.is_empty() {
                let pending = core::mem::take(&mut fresh.pending);
                for entry in pending {
                    if self.live_function(entry.main).is_some() {
                        fresh.pending.push(entry);
                    } else {
                        to_release.push(entry.deferred);
                    }
                }
            }
        }
        for deferred in to_release {
            deferred.release();
        }
    }

    fn next_function(&self) -> u32 {
        u32::try_from(self.code.len()).expect("fewer than 2^32 functions")
    }

    /// Gives `functions` their ids, for a script whose first function is `base`. See [`Loaded::new`] for `first`.
    fn load_functions(&self, mc: &j8framework::Mutation<'_>, base: u32, first: u32, functions: impl IntoIterator<Item = j8bytecode::Function>, script: Arc<source::Script>) -> Code {
        let m = mc.gc_scope();
        let mut codes = Vec::new();
        for func in functions {
            let id = FuncId(self.next_function());
            let h = m.alloc_handle(Loaded::new(base, first, id, func, &self.context_shapes));
            h.this.set(h.id());
            codes.push(Code::new(h));
            self.code.push((mc.weak::<LoadedBrand>(h.get()), Code::new(h)));
        }
        let unit = Code::new(m.alloc_handle(Unit { info: ScriptInfo { object_proto: GcSlot::default(), global: GcSlot::default() }, codes: codes.clone().into_boxed_slice(), script }));
        for c in &codes {
            unsafe { c.get::<Loaded>() }.info.set_script(unit);
        }
        unit
    }

    /// Compiles `loaded`, whose code was left for its first call.
    #[cold]
    #[inline(never)]
    fn compile_deferred(&self, mc: &j8framework::Mutation<'_>, loaded: &Loaded) {
        let deferred = loaded.deferred.as_ref().expect("only a deferred function has no body");
        let mut functions = deferred.compile().functions.into_iter();
        let own = functions.next().expect("the function itself");
        // Function 0 of the unit is `loaded`, so the ones inside it count from 1.
        let first = self.next_function().wrapping_sub(1);
        let mut body = Body::new(first, own.code, own.scope.as_deref(), &self.context_shapes);
        if functions.len() > 0 {
            let script = Arc::clone(loaded.script().expect("a loaded function has its script"));
            body.inner = Some(self.load_functions(mc, loaded.base, first, functions, script));
        }
        _ = loaded.body.set(Box::new(body));
    }

    /// The function's code, which is compiled again if it was let go of.
    fn bytecode_of<'l>(&self, loaded: &'l Loaded) -> &'l j8bytecode::Code {
        loaded.body().code.get_or_init(|| {
            let deferred = loaded.deferred.as_ref().expect("only the code of a deferred function goes");
            if !loaded.waits {
                // It was compiled with what is around it. On its own it is function 0, followed by those inside it as before.
                loaded.body().functions.set(loaded.id.0);
            }
            deferred.compile().functions.swap_remove(0).code
        })
    }

    /// Lets go of the code of all functions that can be compiled again, as most of a page's run only while it loads.
    ///
    /// # Safety
    /// Nothing runs, and nothing is paused but generators.
    unsafe fn forget_code(&self) {
        if self.tier.is_some() || self.debug.is_some() {
            return;
        }
        // Sanderling: drop any retained ASTs whenever code is forgotten (host shrink GC or `forget-code`).
        self.release_retained_trees(false);
        self.lookups.forget();
        self.bindings.forget();
        // SAFETY: nothing runs.
        unsafe { self.callees.forget() };
        // SAFETY: they are there.
        let all = || self.code.iter().filter(|(weak, _)| !weak.is_cleared()).map(|(_, code)| unsafe { code.get::<Loaded>() });
        let (mut stay, mut go) = (Vec::new(), Vec::new());
        for loaded in all() {
            // Who calls it has to ask once, which shows that it is called.
            loaded.direct.set(None);
            match loaded.prepared.get() {
                Some(prepared) if !cfg!(feature = "forget-code") && prepared.heat.stays() => {
                    // SAFETY: nothing runs.
                    unsafe { prepared.heat.end_older() };
                    stay.push(prepared);
                }
                _ => go.push(loaded),
            }
        }
        for prepared in stay {
            prepared.heat.holds().iter().filter_map(|&f| self.live_function(f)?.prepared.get()).for_each(|merged| merged.heat.hold());
        }
        for loaded in go.into_iter().filter(|loaded| !loaded.prepared.get().is_some_and(|prepared| prepared.heat.is_held())) {
            // SAFETY: nothing runs, so it does not.
            unsafe { loaded.forget() };
        }
    }

    fn context_shape(&self, id: ShapeId) -> &ContextShape {
        self.context_shapes.get(id.0 as usize).expect("shape ids come from load")
    }

    #[inline]
    fn code(&self, c: &Closure<'_>) -> &Loaded {
        match c.code {
            Some(code) => unsafe { code.get() },
            None => self.function(c.func),
        }
    }

    pub fn live_functions(&self) -> usize {
        self.code.iter().filter(|(w, _)| !w.is_cleared()).count()
    }

    fn function(&self, f: FuncId) -> &Loaded {
        self.live_function(f).expect("the code of a live function")
    }

    fn live_function(&self, f: FuncId) -> Option<&Loaded> {
        let (weak, code) = self.code.get(f.0 as usize)?;
        (!weak.is_cleared()).then(|| unsafe { code.get() })
    }

    /// Opens a frame for `closure` at `base`: `r0` the callee, `r1` the receiver, the parameters from `r2`. The
    /// arguments may already be in place (`Args::Regs` from `base + 2`); otherwise they are copied there.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    #[inline]
    fn open<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        closure: Closure<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        how: Opening<'scope>,
        base: usize,
        ret: usize,
    ) -> Frame {
        debug_assert!(!callee.as_object().is_some_and(|o| a.is_elsewhere(o)), "a function runs in its own realm");
        a.profiler.enter(closure.func);
        if loaded.body.get().is_none() {
            self.compile_deferred(a.mc, loaded);
        }
        let code = self.bytecode_of(loaded);
        self.warm(loaded, loaded.prepared());
        let receiver = match this.kind() {
            _ if let Opening::Construct(target) = how && loaded.derived => target,
            _ if !loaded.wraps_this.get() => this,
            ValueKind::Undefined | ValueKind::Null => Value::Object(a.document_all(this).unwrap_or_else(|| a.context.global_this())),
            ValueKind::Object(_) | ValueKind::Uninit => this,
            prim => a.to_object(Value::from(prim)).map_or(Value::from(prim), Value::Object),
        };
        let argc = args.len();
        let side = st.side.len();
        let (new_target, constructed) = match how {
            Opening::Call => (Value::Undefined, Value::Uninit),
            Opening::Construct(nt) => (nt, this),
            Opening::Resume(co) => (co.into(), Value::Uninit),
        };
        st.side.extend_from_slice(&[new_target, constructed]);
        if loaded.prepared().keeps_args {
            for i in 0..argc {
                let v = args.get(&st.regs, i);
                st.side.push(v);
            }
        }
        let params = usize::from(code.params);
        let top = base + usize::from(code.registers).max(2 + params);
        let in_place = matches!(args, Args::Regs { first, .. } if first == base + 2);
        let passed = argc.min(params);
        let copied: Vec<Value<'scope>> = if in_place { Vec::new() } else { (0..passed).map(|i| args.get(&st.regs, i)).collect() };
        if st.regs.len() < top {
            st.regs.resize(top, Value::Undefined);
        }
        st.regs.truncate(top);
        st.regs[base] = callee;
        st.regs[base + 1] = receiver;
        for (r, v) in st.regs[base + 2..].iter_mut().zip(copied) {
            *r = v;
        }
        st.regs[base + 2 + passed..top].fill(Value::Undefined);
        Frame { func: closure.func, loaded: LoadedRef::from(loaded), pc: 0, insn: 0, base, registers: top - base, ret: st.result(ret), side, argc, note: Frame::SLOW, construct: matches!(how, Opening::Construct(_)) }
    }

    /// As [`Self::open`] for the common call, of a function that ran before and has its arguments in place. False if it is not one.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    #[expect(clippy::inline_always, reason = "there are few places, and each has another `how`")]
    #[inline(always)]
    fn open_in_place<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, func: FuncId, callee: Value<'scope>, this: Value<'scope>, argc: usize, how: Opening<'scope>, base: usize, ret: usize) -> bool {
        let Some(prepared) = loaded.prepared.get() else { return false };
        let (new_target, constructed) = match how {
            Opening::Call if !loaded.class_constructor => (Value::Undefined, Value::Uninit),
            Opening::Construct(new_target) => (new_target, this),
            _ => return false,
        };
        let receiver = if let Opening::Construct(target) = how && loaded.derived {
            target
        } else if !loaded.wraps_this.get() || this.as_object().is_some() || matches!(how, Opening::Construct(_)) {
            this
        } else if this.is_nullish() {
            Value::Object(a.context.global_this())
        } else {
            return false;
        };
        a.profiler.enter(func);
        if !prepared.heat.is_made() {
            self.warm(loaded, prepared);
        }
        let params = usize::from(prepared.params);
        let top = base + usize::from(prepared.registers).max(2 + params);
        let filled = base + 2 + argc.min(params);
        let regs = &mut st.regs;
        regs[base + 1] = receiver;
        // Keep the full layout for constructors, saved arguments and external tiers.
        let side = if matches!(how, Opening::Call) && !prepared.keeps_args && self.tier.is_none() && self.debug.is_none() {
            Frame::NO_HEADER
        } else {
            let side = st.side.len();
            st.side.extend_from_slice(&[new_target, constructed]);
            if prepared.keeps_args {
                st.side.extend_from_slice(&regs[base + 2..base + 2 + argc]);
            }
            side
        };
        regs.truncate(filled);
        regs.resize(top, Value::Undefined);
        // The callee is in its place for some instructions only.
        st.regs[base] = callee;
        let ret = st.result(ret);
        st.frames.push(Frame { func, loaded: LoadedRef::from(loaded), pc: 0, insn: 0, base, registers: top - base, ret, side, argc, note: Frame::SLOW, construct: matches!(how, Opening::Construct(_)) });
        true
    }

    /// Whether an execution can go on in another frame with nothing to charge, to grant or to look at: then [`Self::goes_on`] would only say so.
    #[inline]
    fn runs_on(&self, budget: &Budget<'_>) -> bool {
        self.owed.get() == 0 && budget.tick > 0 && !budget.interrupted && self.tier.is_none() && self.debug.is_none()
    }

    /// What the running [`Op::Call`] or [`Op::CallNamed`] `w`, at `insn`, calls, if finding that takes no call of the engine's own functions.
    #[expect(clippy::inline_always, reason = "see `Executor::step_short`")]
    #[inline(always)]
    fn callee_short<'scope, const NAMED: bool>(a: &Scope<'scope, '_>, prepared: &ExecutionData, w: j8bytecode::Insn, insn: usize, window: &interp::Window<'scope>) -> Option<Value<'scope>> {
        if !NAMED {
            return Some(window.get(w.b()));
        }
        let (this, ic) = (window.get(w.b() + 1), prepared.property_ic(insn));
        match this.as_object() {
            Some(o) => ic.get_near(o),
            None => this.as_string().and_then(|s| ic.text_near(&s, a.context.string_proto)),
        }
    }

    /// As [`Self::call_in_place`] for the running [`Op::Call`] or [`Op::CallNamed`] `w`, which it records too, if that takes no call of the engine's own
    /// functions. False, and nothing done, if it does. `callee` is from [`Self::callee_short`].
    #[expect(clippy::inline_always, reason = "see `Executor::step_short`")]
    #[inline(always)]
    fn call_short<'scope, const NAMED: bool>(&self, a: &Scope<'scope, '_>, st: &mut State<'scope>, prepared: &ExecutionData, w: j8bytecode::Insn, caller: &Frame, window: &interp::Window<'scope>, callee: Value<'scope>, budget: &mut Budget<'_>) -> bool {
        let insn = caller.insn;
        let (argc, base) = (usize::from(w.a()), caller.base + usize::from(w.b()));
        let this = window.get(w.b() + 1);
        let Some(closure) = callee.as_object().filter(|o| o.get().owner() == a.mc.owner()).and_then(|o| o.closure()) else { return false };
        let Some(code) = closure.code else { return false };
        // SAFETY: the code of a function that is alive is, and nothing here collects.
        let loaded: &Loaded = unsafe { code.get() };
        let Some(own) = loaded.prepared.get() else { return false };
        let receiver = if !loaded.wraps_this.get() || this.as_object().is_some() {
            this
        } else if this.is_nullish() {
            Value::Object(a.context.global_this())
        } else {
            return false;
        };
        let params = usize::from(own.params);
        let registers = usize::from(own.registers).max(2 + params);
        let room = st.regs.capacity() >= base + registers && st.frames.len() < st.frames.capacity();
        if loaded.class_constructor || own.keeps_args || !room || Self::at_the_end(st) || a.profiler.is_enabled() || !self.stays_cold(own) {
            return false;
        }
        if let Some(calls) = prepared.calls.get() {
            let seen = if NAMED { prepared.call_ic(insn) } else { calls.get(prepared.feedback[insn] as usize).map(|(_, seen)| seen) };
            debug_assert!(NAMED || calls[prepared.feedback[insn] as usize].0 as usize == insn, "the feedback of this call");
            if !seen.is_some_and(|seen| seen.again(closure.func)) {
                return false;
            }
        }
        // An unnamed call already has its callee in the first register.
        if NAMED {
            window.set(w.b(), callee);
        }
        window.set(w.b() + 1, receiver);
        st.regs.truncate(base + 2 + argc.min(params));
        // These are ordinary calls with no saved arguments. Frame::new_target and
        // Frame::constructed already supply the two defaults for a missing header.
        let side = Frame::NO_HEADER;
        let ret = usize::from(if NAMED { w.b() } else { w.d() });
        // SAFETY: there is room, see above.
        unsafe { fill(&mut st.regs, base + registers) };
        // Most functions start with ContextOf on the callee. Reuse the
        // closure we just resolved. Only fold the ordinary handler, never
        // an entry into machine code, first-run tracking or type recording.
        let mut pc = 0;
        if let Some(&first) = own.code.insns.first()
            && first.a() == 0 && own.handlers[0].get() == interp::HandlerIndex::CONTEXT_OF
        {
            st.regs[base + usize::from(first.d())] = closure.env.map_or(Value::Undefined, Value::context);
            budget.tick -= 1;
            pc = 1;
        }
        // SAFETY: the frame capacity was checked together with the registers.
        unsafe {
            put(&mut st.frames, Frame { func: closure.func, loaded: LoadedRef::from(loaded), pc, insn: 0, base, registers, ret, side, argc, note: Frame::SLOW, construct: false });
        }
        true
    }

    /// What the running [`Op::Call`] or [`Op::CallNamed`] `w` gives, if it calls one of the engine's functions that only look at what they get, and that
    /// takes no call here. Records it too. False, and nothing done, if it does not. `native` is what [`Self::callee_short`] found.
    #[expect(clippy::inline_always, reason = "see `Executor::step_short`")]
    #[inline(always)]
    fn answer_short<'scope, const NAMED: bool>(prepared: &ExecutionData, w: j8bytecode::Insn, f: &Frame, window: &interp::Window<'scope>, native: &j8framework::Native) -> bool {
        if w.a() == 0 {
            return false;
        }
        let (this, first) = (window.get(w.b() + 1), window.get(w.b() + 2));
        let answer = match (native.reads, native.asks) {
            (j8framework::Reads::CharCodeAt, _) => this.as_string().zip(first.as_number()).and_then(|(s, at)| s.letter_near(at)).map(|unit| Value::Number(unit.into())),
            (_, j8framework::Asks::IsArray) => j8framework::Asks::IsArray.answer(this, first),
            _ => None,
        };
        let Some(answer) = answer else { return false };
        if prepared.calls.get().is_some() {
            let seen = if NAMED { prepared.call_ic(f.insn) } else { prepared.calls.get().and_then(|calls| calls.get(prepared.feedback[f.insn] as usize)).map(|(_, seen)| seen) };
            if !seen.is_some_and(|seen| seen.again_native(native.f as usize)) {
                return false;
            }
        }
        if NAMED {
            window.set(w.b(), answer);
        } else {
            window.set(w.d(), answer);
        }
        true
    }

    /// Calls the function in the window at `base`, if all goes as mostly. False if it does not, and nothing is done.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    #[inline(never)]
    fn call_in_place<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, callee: Value<'scope>, this: Value<'scope>, argc: usize, base: usize, ret: usize) -> bool {
        let Some(closure) = callee.as_object().filter(|&o| !a.is_elsewhere(o)).and_then(|o| o.closure()) else { return false };
        st.level() + 1 < STACK_LIMIT && self.open_in_place(a, st, self.code(&closure), closure.func, callee, this, argc, Opening::Call, base, ret)
    }

    fn env_index(slot: u16) -> usize {
        usize::from(slot).saturating_sub(Context::MIN_SLOTS as usize)
    }

    fn resolve<'a, 'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        regs: &[Value<'scope>],
        mut callee: Value<'scope>,
        mut this: Value<'scope>,
        args: Args<'a, 'scope>,
        level: usize,
    ) -> Result<Callee<'a, 'scope>, Error> {
        let mut args = Argv::Same(args);
        while let ValueKind::Object(o) = callee.kind() {
            let step = if let Some(c) = o.closure() {
                CallStep::Closure(c)
            } else if let Some(n) = o.native() {
                if n.forward == j8framework::Forward::No { CallStep::Native(n) } else { CallStep::Forward(n) }
            } else {
                match &o.borrow().kind {
                    ObjectKind::Function(c) => CallStep::Closure(*c),
                    ObjectKind::Resolver { .. } => CallStep::Resolver,
                    ObjectKind::Proxy(p) if p.callable => CallStep::Proxy,
                    ObjectKind::Exotic { by, .. } if by.calls() != j8framework::Calls::No => CallStep::Proxy,
                    ObjectKind::NativeClosure(c) => CallStep::NativeClosure(c.f),
                    ObjectKind::Native(n) if n.forward != j8framework::Forward::No => CallStep::Forward(*n),
                    ObjectKind::Native(n) => CallStep::Native(*n),
                    ObjectKind::Bound(b) => CallStep::Bound(b.target, b.this, b.args.clone()),
                    _ => break,
                }
            };
            if let CallStep::Forward(n) = step
                && n.forward != j8framework::Forward::Reflect
                && a.is_callable(this)
            {
                let target = this;
                let mut rest = args.slice(regs).iter().copied();
                this = rest.next().unwrap_or_default();
                let list = match n.forward {
                    j8framework::Forward::Apply => match rest.next().unwrap_or_default().kind() {
                        ValueKind::Undefined | ValueKind::Null => Vec::new(),
                        list => a.at_home_of(o, |a| a.list_from_array_like(Value::from(list)))?,
                    },
                    _ => rest.collect(),
                };
                (callee, args) = (target, Argv::Owned(list));
                continue;
            }
            let r = match step {
                CallStep::Closure(_) if a.is_elsewhere(o) => self.native_at(a, level, Value::Undefined, |a| a.call(callee, this, args.slice(regs))),
                CallStep::Closure(c) => {
                    let loaded = self.code(&c);
                    if loaded.class_constructor {
                        return Err(a.throw(ErrorKind::Type, &alloc::format!("Class constructor {} cannot be invoked without 'new'", loaded.info.name.as_str())));
                    }
                    return Ok(Callee::Closure { closure: c, callee, this, args });
                }
                CallStep::Resolver => self.deep(level, || a.at_home_of(o, |a| a.run_resolver(o, args.slice(regs).first().copied().unwrap_or_default()))),
                CallStep::Proxy => self.deep(level, || a.proxy_call(o, this, args.slice(regs))),
                CallStep::NativeClosure(f) => self.native_at(a, level, Value::Undefined, |a| a.at_home_of(o, |a| f(a, o, this, args.slice(regs)))),
                CallStep::Native(n) | CallStep::Forward(n) => self.native_at(a, level, Value::Undefined, |a| a.at_home_of(o, |a| (n.f)(a, this, args.slice(regs)))),
                CallStep::Bound(target, bound_this, mut bound_args) => {
                    let more = args.slice(regs);
                    if bound_args.len() + more.len() > MOST_BOUND {
                        return Err(a.throw(ErrorKind::Range, "Maximum call stack size exceeded"));
                    }
                    bound_args.extend_from_slice(more);
                    (callee, this, args) = (target, bound_this, Argv::Owned(bound_args));
                    continue;
                }
            };
            return r.map(Callee::Done);
        }
        let what = a.describe(callee);
        Err(a.throw(ErrorKind::Type, &alloc::format!("{what} is not a function")))
    }

    fn construct_closure<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, f: j8framework::ClosureFn, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let own = o.own(a.mc, "prototype").and_then(Value::as_object);
        let proto = a.proto_from_ctor(new_target, own.unwrap_or(a.context.object_proto))?;
        let this: Value<'scope> = ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into();
        let outer = core::mem::replace(&mut a.new_target, new_target);
        let r = f(a, o, this, args);
        a.new_target = outer;
        let v = r?;
        Ok(if v.as_object().is_some() { v } else { this })
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of a construction, and whether it comes straight from the interpreter")]
    fn prepare<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        mut callee: Value<'scope>,
        mut args: Vec<Value<'scope>>,
        mut new_target: Value<'scope>,
        level: usize,
        base: usize,
        ret: usize,
        dispatched: bool,
    ) -> Result<Prepared<'scope>, Error> {
        while let ValueKind::Object(o) = callee.kind() {
            let step = match &o.borrow().kind {
                ObjectKind::Function(c) => CallStep::Closure(*c),
                ObjectKind::Native(n) if n.constructor => CallStep::Native(*n),
                ObjectKind::NativeClosure(c) if c.constructor => CallStep::NativeClosure(c.f),
                ObjectKind::Bound(b) => CallStep::Bound(b.target, b.this, b.args.clone()),
                ObjectKind::Proxy(p) if p.constructor => CallStep::Proxy,
                ObjectKind::Exotic { by, .. } if by.calls() == j8framework::Calls::Construct => CallStep::Proxy,
                _ => break,
            };
            return match step {
                CallStep::Closure(_) if a.is_elsewhere(o) => self.native_at(a, level, Value::Undefined, |a| a.construct(callee, &args, new_target)).map(Prepared::Done),
                CallStep::Closure(closure) => {
                    let loaded = self.code(&closure);
                    if !(loaded.constructs || loaded.class_constructor) {
                        break;
                    }
                    let this = if loaded.derived { Value::Uninit } else { Value::Object(self.create_this(a, loaded, new_target)?) };
                    Ok(Prepared::Frame(self.open(a, st, loaded, closure, callee, this, Args::Values(&args), Opening::Construct(new_target), base, ret)))
                }
                CallStep::Native(n) => {
                    let r = self.native_in(a, level, new_target, dispatched, |a| a.at_home_of(o, |a| (n.f)(a, Value::Undefined, &args)));
                    let Some(obj) = (r?).as_object() else { unreachable!("built-in constructors return objects") };
                    Ok(Prepared::Done(obj.into()))
                }
                CallStep::NativeClosure(f) => self.deep(level, || a.at_home_of(o, |a| Self::construct_closure(a, o, f, &args, new_target))).map(Prepared::Done),
                CallStep::Proxy => self.deep(level, || a.proxy_construct(o, &args, new_target)).map(Prepared::Done),
                CallStep::Bound(target, _, mut bound_args) => {
                    if matches!(new_target.kind(), ValueKind::Object(t) if ScopeLocal::ptr_eq(t, o)) {
                        new_target = target;
                    }
                    if bound_args.len() + args.len() > MOST_BOUND {
                        return Err(a.throw(ErrorKind::Range, "Maximum call stack size exceeded"));
                    }
                    bound_args.extend(args);
                    (callee, args) = (target, bound_args);
                    continue;
                }
                CallStep::Resolver | CallStep::Forward(_) => unreachable!("not built for construction"),
            };
        }
        let what = a.describe(callee);
        Err(a.throw(ErrorKind::Type, &alloc::format!("{what} is not a constructor")))
    }

    fn create_this<'scope>(&self, a: &mut Scope<'scope, '_>, ctor: &Loaded, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let size = new_target.as_object().map_or(0, |class| self.instance_size(ctor, class));
        let proto = match new_target.kind() {
            ValueKind::Object(o) => {
                let prototype = ctor.prototype.get_or_init(Box::default);
                match prototype.get(o) {
                    Some(v) => v,
                    None => {
                        let v = a.get_named(new_target, "prototype")?;
                        prototype.fill_get(a.mc, o, "prototype");
                        v
                    }
                }
            }
            _ => a.get_named(new_target, "prototype")?,
        };
        let proto = match proto.as_object() {
            Some(proto) => proto,
            None => a.fallback_proto(new_target, a.context.object_proto)?,
        };
        Ok(ObjectData::ordinary(a.mc, Some(proto), size))
    }

    /// How many properties the object may get that `ctor` makes for `new_target`, by what those before got: the constructors of classes that extend
    /// others add to it.
    fn instance_size(&self, ctor: &Loaded, new_target: JsObject<'_>) -> usize {
        let class = new_target.closure().map_or(0, |closure| self.code(&closure).instance_size.get());
        usize::from(class.max(ctor.instance_size.get()))
    }

    /// What a constructing frame returns for `v`: an object, or the constructed `this`.
    fn constructed<'scope>(&self, a: &Scope<'scope, '_>, st: &State<'scope>, loaded: &Loaded, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let f = st.f();
        if let Some(o) = v.as_object().filter(|_| f.construct && loaded.derived) {
            loaded.note_instance(o);
        }
        if !f.construct || v.as_object().is_some() {
            return Ok(v);
        }
        if loaded.derived {
            return Err(self.refuse(a, st, ErrorKind::Type, "Derived constructors may only return object or undefined"));
        }
        let this = f.constructed(&st.side, &st.regs);
        if let Some(o) = this.as_object() {
            loaded.note_instance(o);
        }
        Ok(this)
    }

    #[inline]
    fn create_closure<'scope>(&self, a: &Scope<'scope, '_>, loaded: &Loaded, k: usize, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        let Some(Constant::Function(n)) = loaded.bytecode().constants.get(k) else { unreachable!("a function constant") };
        self.function_object(a, Closure::new(FuncId(loaded.body().functions.get().wrapping_add(*n)), env))
    }

    /// The constructor that `class` hands all of its work to: itself unless it is a derived one without anything of its own, or that is not known yet. No
    /// script sees that the others in between are left out.
    // Sanderling: `prepared.forwards` is only ever true for derived constructors (`Op::ConstructForward`),
    // so short-circuit on `!loaded.derived` (inline bool on `Loaded`) without chasing `prepared` or `proto`.
    #[inline]
    fn maker<'scope>(&self, class: Value<'scope>) -> Value<'scope> {
        if self.debug.is_some() {
            return class;
        }
        let Some(o) = class.as_object() else { return class };
        let Some(closure) = o.closure() else { return class };
        let loaded = self.code(&closure);
        if !loaded.derived {
            return class;
        }
        self.maker_derived(o, loaded)
    }

    fn maker_derived<'a, 'scope>(&'a self, mut o: JsObject<'scope>, mut loaded: &'a Loaded) -> Value<'scope> {
        loop {
            if !loaded.derived || !loaded.prepared.get().is_some_and(|prepared| prepared.forwards) {
                return o.into();
            }
            let Some(parent) = o.get().proto() else { return o.into() };
            match parent.closure() {
                Some(closure) => {
                    let parent_loaded = self.code(&closure);
                    if !parent_loaded.constructs && !parent_loaded.class_constructor {
                        return o.into();
                    }
                    o = parent;
                    loaded = parent_loaded;
                }
                None if parent.native().is_some_and(|native| native.constructor) => return parent.into(),
                None => return o.into(),
            }
        }
    }

    fn function_object<'scope>(&self, a: &Scope<'scope, '_>, mut closure: Closure<'scope>) -> JsObject<'scope> {
        let loaded = self.function(closure.func);
        closure.code = Some(loaded.code());
        let proto = match (loaded.generator, loaded.asynchronous) {
            (true, true) => a.context.async_generator_function_proto,
            (true, false) => a.context.generator_function_proto,
            (false, true) => a.context.async_function_proto,
            (false, false) => a.context.function_proto,
        };
        let fo = ObjectData::function(a.mc, proto, closure);
        let length = Value::Number(f64::from(loaded.info.length));
        let name = Value::lazy(Lazy::FunctionName);
        let prototype = if loaded.generator {
            let base = if loaded.asynchronous { a.context.async_generator_proto } else { a.context.generator_proto };
            Some((ObjectData { proto: Some(base), ..ObjectData::default() }.alloc(a.mc).into(), true))
        } else if loaded.no_prototype || loaded.asynchronous {
            None
        } else if !loaded.class_constructor && self.makes_prototypes_later(a, loaded) {
            Some((Value::lazy(Lazy::Prototype), true))
        } else {
            let p = a.object();
            match loaded.prototype_shape.get() {
                Some(shape) => p.fill(a.mc, unsafe { shape.handle() }, [Slot::Data(fo.into())]),
                None => p.define(a.mc, "constructor", Property::hidden(fo.into())),
            }
            Self::remember_shape(&loaded.prototype_shape, p, 1);
            Some((p.into(), !loaded.class_constructor))
        };
        match loaded.function_shape.get() {
            Some(shape) => fo.fill(a.mc, unsafe { shape.handle() }, [Slot::Data(length), Slot::Data(name)].into_iter().chain(prototype.map(|(p, _)| Slot::Data(p)))),
            None => {
                Self::keep_global(a, loaded);
                let prop = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
                fo.define(a.mc, "length", prop(length));
                fo.define(a.mc, "name", prop(name));
                if let Some((p, writable)) = prototype {
                    fo.define(a.mc, "prototype", Property { slot: Slot::Data(p), enumerable: false, writable, configurable: false });
                }
            }
        }
        Self::remember_shape(&loaded.function_shape, fo, 2 + usize::from(prototype.is_some()));
        fo
    }

    /// The places for the strings in literal `k`, by property or element.
    fn literal_texts(loaded: &Loaded, k: usize) -> &Table<KeptString> {
        let places = |c: &Constant| match c {
            Constant::Object(b) => b.properties.len(),
            Constant::Array(b) => b.elements.len(),
            _ => 0,
        };
        &loaded.prepared().literal_texts.get_or_init(|| loaded.bytecode().constants.iter().map(|c| (0..places(c)).map(|_| KeptString::default()).collect()).collect())[k]
    }

    /// As [`Self::literal`], with a string kept in `text`.
    #[inline]
    fn kept_literal<'scope>(a: &Scope<'scope, '_>, v: &LiteralValue, text: &KeptString) -> Value<'scope> {
        match v {
            LiteralValue::String(s) => a.constant_string(text, s).into(),
            _ => Self::literal(a, v),
        }
    }

    fn object_literal<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, k: usize) -> JsObject<'scope> {
        let Some(Constant::Object(b)) = loaded.bytecode().constants.get(k) else { unreachable!("an object boilerplate") };
        let ob = a.object_with(b.properties.len());
        let cache = &loaded.prepared().literals.get_or_init(|| loaded.bytecode().constants.iter().map(|_| Cell::new(None)).collect())[k];
        let texts = Self::literal_texts(loaded, k);
        let value = |(v, text): (&Option<LiteralValue>, &KeptString)| v.as_ref().map_or(Value::Undefined, |v| Self::kept_literal(a, v, text));
        match cache.get() {
            Some(shape) => {
                ob.fill(a.mc, unsafe { shape.handle() }, b.properties.iter().map(|(_, v)| v).zip(texts).map(|v| Slot::Data(value(v))));
                return ob;
            }
            None => {
                // Sanderling: build the final `Shape` in one shot (`O(N)`) for medium/large
                // boilerplates (`9..=MAX_FAST`) with distinct non-index non-`__proto__` keys.
                if let Some(shape) = j8framework::Shape::try_build_plain(a.mc, a.context.object_proto, b.properties.iter().map(|(key, _)| &**key)) {
                    ob.fill(a.mc, shape, b.properties.iter().map(|(_, v)| v).zip(texts).map(|v| Slot::Data(value(v))));
                } else {
                    for ((key, v), text) in b.properties.iter().zip(texts) {
                        ob.define(a.mc, key, Property::data(value((v, text))));
                    }
                }
            }
        }
        Self::remember_shape(cache, ob, b.properties.len());
        ob
    }

    fn regexp_literal<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, pattern: usize, bits: u16) -> Result<Value<'scope>, Error> {
        let k = pattern;
        let lone = match loaded.bytecode().constants.get(k) {
            Some(Constant::Utf16(u)) => Some(u.as_ref()),
            _ => None,
        };
        match (a.context.regexp_literal.get().0, lone) {
            (Some(literal), None) => literal(a, Self::name_at(loaded, pattern), bits),
            (_, lone) => {
                let mut flags = [0u8; REGEXP_FLAGS.len()];
                let mut n = 0;
                for (c, b) in REGEXP_FLAGS {
                    if bits & b != 0
                        && let Some(f) = flags.get_mut(n)
                    {
                        *f = c;
                        n += 1;
                    }
                }
                let flags = core::str::from_utf8(flags.get(..n).unwrap_or_default()).unwrap_or_default();
                let p = match lone {
                    Some(u) => a.string_units(u),
                    None => a.string(Self::name_at(loaded, pattern)),
                };
                let fl = a.string(flags);
                a.call(a.context.regexp_ctor.into(), Value::Undefined, &[p.into(), fl.into()])
            }
        }
    }

    /// Whether [`Lazy::Prototype`] will know what the `prototype` of this function, which is being made, is to inherit from: that of the first realm to
    /// make functions of the script.
    fn makes_prototypes_later(&self, a: &Scope<'_, '_>, loaded: &Loaded) -> bool {
        let Some(unit) = loaded.unit() else { return false };
        // SAFETY: a function's unit is there for as long as the function.
        let known = &unsafe { unit.get::<Unit<'_>>() }.info.object_proto;
        match known.get() {
            Some(proto) => ScopeLocal::ptr_eq(proto, a.context.object_proto),
            None => {
                known.set(a.mc.gc_scope(), Some(a.context.object_proto));
                true
            }
        }
    }

    /// Has the functions of the script of `loaded`, one of which is made for the first time, keep their realm.
    fn keep_global(a: &Scope<'_, '_>, loaded: &Loaded) {
        let Some(unit) = loaded.unit() else { return };
        // SAFETY: a function's unit is there for as long as the function.
        let known = &unsafe { unit.get::<Unit<'_>>() }.info.global;
        if known.get().is_none() {
            known.set(a.mc.gc_scope(), Some(a.context.global));
        }
    }

    fn remember_shape(cache: &Cell<Option<ShapeKey>>, o: JsObject<'_>, n: usize) {
        if cache.get().is_some() {
            return;
        }
        cache.set(o.get().props().shape().filter(|s| s.len() == n).map(ShapeKey::from));
    }

    fn script_slot<'scope>(&self, a: &Scope<'scope, '_>, name: &str) -> Option<(JsEnv<'scope>, usize, Mutability)> {
        // The names of all of them.
        a.context.script_scope.get().props().position(name)?;
        a.context.script_contexts.get().iter().find_map(|e| {
            let (i, n) = self.context_shape(e.shape?).slot(name)?;
            Some((*e, i, Mutability::from(n)))
        })
    }

    #[cold]
    fn uninitialized(a: &Scope<'_, '_>, name: &str) -> Error {
        a.throw(ErrorKind::Reference, &alloc::format!("Cannot access '{name}' before initialization"))
    }

    /// What the getter `g` with the function `f` gives for `o`. If that is always the same, it is asked only once between collections.
    fn closure_at_getter<'scope>(&self, a: &mut Scope<'scope, '_>, (f, constant): (j8framework::ClosureFn, bool), g: JsObject<'scope>, o: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        let before = a.mc.generation();
        if constant && let Some(v) = self.lookups.constant(before, o, g) {
            return Ok(v);
        }
        let v = self.native_at(a, self.deeper(a)?, Value::Undefined, |a| a.at_home_of(g, |a| f(a, g, o.into(), &[])))?;
        if constant && a.mc.generation() == before {
            self.lookups.keep_constant(a.mc, o, g, v);
        }
        Ok(v)
    }

    fn global_load<'scope>(&self, a: &mut Scope<'scope, '_>, cache: &ic::GlobalIc, name: &str, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        if name == SCRIPT_THIS {
            return Ok(Value::Object(a.context.global_this()));
        }
        let (scope, global) = (a.context.script_scope, a.context.global);
        if let Some(v) = cache.find(a.mc, &a.context.script_scope, global) {
            return Ok(v);
        }
        if let Some(g) = cache.getter(scope, global) {
            return match g.native_closure() {
                Some(getter) => self.closure_at_getter(a, getter, g, global),
                None => a.call(g.into(), global.into(), &[]),
            };
        }
        if let Some((e, i, mutability)) = self.script_slot(a, name) {
            let v = e.load(i);
            if matches!(v.kind(), ValueKind::Uninit) {
                return Err(Self::uninitialized(a, name));
            }
            cache.note_lexical(a.mc, &a.context.script_scope, e.place(i), mutability == Mutability::Mutable);
            return Ok(v);
        }
        let g = Value::Object(global);
        if !a.has_property(g, name)? {
            if inside_typeof {
                return Ok(Value::Undefined);
            }
            return Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined")));
        }
        let v = a.get_named(g, name)?;
        cache.fill(scope, global, name);
        Ok(v)
    }

    fn global_store<'scope>(&self, a: &mut Scope<'scope, '_>, cache: &ic::GlobalIc, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        let (scope, global) = (a.context.script_scope, a.context.global);
        if let Some((o, at)) = cache.writable(scope, global)
            && let Slot::Data(_) = o.get().props().slot(at)
        {
            o.get().set_at(a.mc, at, v);
            cache.note_place(a.mc, &a.context.script_scope, o, at);
            return Ok(());
        }
        if let Some((e, i, mutability)) = self.script_slot(a, name) {
            if matches!(e.load(i).kind(), ValueKind::Uninit) {
                return Err(Self::uninitialized(a, name));
            }
            if mutability != Mutability::Mutable {
                return Err(a.throw(ErrorKind::Type, "Assignment to constant variable."));
            }
            Env::set(e, a.mc, i, v);
            cache.note_lexical(a.mc, &a.context.script_scope, e.place(i), true);
            return Ok(());
        }
        let g = Value::Object(global);
        if strict && !a.has_property(g, name)? {
            return Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined")));
        }
        a.put_named(g, name, v, strict)?;
        cache.fill(scope, global, name);
        Ok(())
    }

    fn lookup<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str) -> Result<Found<'scope>, Error> {
        if matches!(name, "this" | "new.target" | ".eval_home" | ".this_function" | ".eval_brand" | ".eval_fields") {
            return Ok(self.lexical_slot(env, name));
        }
        let mut e = env;
        let mut way = scopes::Way::new();
        match env.and_then(|c| self.scopes.find(c, name)) {
            Some(Some((c, i, mutability))) => return Ok(Found::Slot(c, i, mutability)),
            // It is in none of them.
            Some(None) => e = None,
            None => {}
        }
        let looked = e;
        while let Some(c) = e {
            way.pass(c);
            if let Some(ext) = c.extension {
                let with = c.shape.is_some_and(|s| self.context_shape(s).kind == ContextKind::With);
                let has = if with { a.has_property(Value::Object(ext), name)? } else { ext.get_own(a.mc, name).is_some() };
                if has && !(with && Self::unscopable(a, ext, name)?) {
                    return Ok(if with { Found::With(ext) } else { Found::Object(ext) });
                }
            }
            if let Some(shape) = c.shape.map(|s| self.context_shape(s)) {
                if let Some((i, n)) = shape.slot(name) {
                    let mutability = Mutability::from(n);
                    if let Some(first) = looked {
                        self.scopes.keep(first, name, way, Some((i, mutability)));
                    }
                    return Ok(Found::Slot(c, i, mutability));
                }
                if matches!(shape.kind, ContextKind::Module | ContextKind::With) {
                    way.lose();
                }
                if shape.kind == ContextKind::Module
                    && let Some(module) = a.modules().iter().find(|m| ScopeLocal::ptr_eq(m.env, c))
                    && let Some(index) = module.info.imports.iter().position(|entry| *entry.local == *name)
                {
                    return Ok(Found::Import(module.imports[index]));
                }
            }
            e = c.parent;
        }
        if let Some(first) = looked {
            self.scopes.keep(first, name, way, None);
        }
        if let Some((e, i, constant)) = self.script_slot(a, name) {
            return Ok(Found::Slot(e, i, constant));
        }
        let g = Value::Object(a.context.global);
        if a.has_property(g, name)? {
            return Ok(Found::Object(a.context.global));
        }
        Ok(Found::Nothing)
    }

    fn lexical_slot<'scope>(&self, mut env: Option<JsEnv<'scope>>, name: &str) -> Found<'scope> {
        while let Some(c) = env {
            if let Some((i, n)) = c.shape.and_then(|s| self.context_shape(s).slot(name)) {
                return Found::Slot(c, i, Mutability::from(n));
            }
            env = c.parent;
        }
        Found::Nothing
    }

    fn unscopable<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, name: &str) -> Result<bool, Error> {
        let u = a.get_symbol(Value::Object(o), a.context.symbols.unscopables, Value::Object(o))?;
        if u.as_object().is_none() {
            return Ok(false);
        }
        let blocked = a.get_named(u, name)?;
        Ok(a.to_boolean(blocked))
    }

    fn lookup_load<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, inside_typeof: bool, strict: bool) -> Result<Value<'scope>, Error> {
        let found = self.lookup(a, env, name)?;
        Self::load_found(a, found, name, inside_typeof, strict)
    }

    fn load_found<'scope>(a: &mut Scope<'scope, '_>, found: Found<'scope>, name: &str, inside_typeof: bool, strict: bool) -> Result<Value<'scope>, Error> {
        match found {
            Found::Slot(c, i, _) => {
                let v = c.load(i);
                if matches!(v.kind(), ValueKind::Uninit) { Err(Self::uninitialized(a, name)) } else { Ok(v) }
            }
            Found::Import(binding) => a.binding_value(binding, name),
            Found::With(o) => Self::load_from_object(a, o, name, strict),
            Found::Object(o) => a.get_named(Value::Object(o), name),
            Found::Nothing if name == "this" => Ok(Value::Object(a.context.global_this())),
            Found::Nothing if inside_typeof => Ok(Value::Undefined),
            Found::Nothing => Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined"))),
        }
    }

    fn lookup_for_call<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, strict: bool) -> Result<(Value<'scope>, Value<'scope>), Error> {
        match self.lookup(a, env, name)? {
            Found::With(o) => Ok((Self::load_from_object(a, o, name, strict)?, Value::Object(o))),
            found => Ok((Self::load_found(a, found, name, false, strict)?, Value::Undefined)),
        }
    }

    fn lookup_store<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        match self.lookup(a, env, name)? {
            Found::Slot(c, i, mutability) => {
                if matches!(c.load(i).kind(), ValueKind::Uninit) {
                    return Err(Self::uninitialized(a, name));
                }
                match mutability {
                    Mutability::Const => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
                    Mutability::FunctionName if strict => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
                    Mutability::FunctionName => Ok(()),
                    Mutability::Mutable => {
                        Env::set(c, a.mc, i, v);
                        Ok(())
                    }
                }
            }
            Found::Import(_) => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            Found::With(o) => Self::store_to_object(a, o, name, v, strict),
            Found::Object(o) => a.put_named(Value::Object(o), name, v, strict),
            Found::Nothing => Self::store_nowhere(a, name, v, strict),
        }
    }

    /// Where `name` is: an object that has it, the context with a variable of that name, or null if it is nowhere.
    fn resolve_reference<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str) -> Result<Value<'scope>, Error> {
        Ok(match self.lookup(a, env, name)? {
            Found::Slot(c, ..) => Value::context(c),
            // Those of a module are looked for again from here.
            Found::Import(_) => env.map_or(Value::Null, Value::context),
            Found::Object(o) | Found::With(o) => o.into(),
            Found::Nothing => Value::Null,
        })
    }

    /// The value of `name` in `base`, which [`Self::resolve_reference`] gave.
    fn load_reference<'scope>(&self, a: &mut Scope<'scope, '_>, base: Value<'scope>, name: &str, strict: bool) -> Result<Value<'scope>, Error> {
        match (base.as_object(), base.as_context()) {
            (Some(o), _) => Self::load_from_object(a, o, name, strict),
            (_, env @ Some(_)) => self.lookup_load(a, env, name, false, strict),
            _ => Self::load_found(a, Found::Nothing, name, false, strict),
        }
    }

    fn store_reference<'scope>(&self, a: &mut Scope<'scope, '_>, base: Value<'scope>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        match (base.as_object(), base.as_context()) {
            (Some(o), _) => Self::store_to_object(a, o, name, v, strict),
            (_, env @ Some(_)) => self.lookup_store(a, env, name, v, strict),
            // The name was nowhere, but it may have become a global variable since.
            _ => self.lookup_store(a, None, name, v, strict),
        }
    }

    /// The value of a variable that is a property of `o`. It was there a moment ago.
    fn load_from_object<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, name: &str, strict: bool) -> Result<Value<'scope>, Error> {
        if a.has_property(o.into(), name)? {
            return a.get_named(o.into(), name);
        }
        if strict { Err(Self::undefined_name(a, name)) } else { Ok(Value::Undefined) }
    }

    fn store_to_object<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        if !a.has_property(o.into(), name)? && strict {
            return Err(Self::undefined_name(a, name));
        }
        a.put_named(o.into(), name, v, strict)
    }

    fn store_nowhere<'scope>(a: &mut Scope<'scope, '_>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        if strict { Err(Self::undefined_name(a, name)) } else { a.put_named(Value::Object(a.context.global), name, v, false) }
    }

    fn undefined_name(a: &Scope<'_, '_>, name: &str) -> Error {
        a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined"))
    }

    fn declaration_context<'scope>(&self, env: Option<JsEnv<'scope>>) -> Option<JsEnv<'scope>> {
        let mut e = env;
        while let Some(c) = e {
            match c.shape.map(|s| self.context_shape(s).kind) {
                Some(ContextKind::Catch | ContextKind::With | ContextKind::Block) => e = c.parent,
                _ => break,
            }
        }
        e
    }

    fn var_scope<'scope>(&self, a: &Scope<'scope, '_>, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        let mut e = env;
        while let Some(c) = e {
            if let (Some(ext), Some(ContextKind::Function)) = (c.extension, c.shape.map(|s| self.context_shape(s).kind)) {
                return ext;
            }
            e = c.parent;
        }
        a.context.global
    }

    fn check_eval<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, kind: j8bytecode::EvalDeclaration) -> Result<(), Error> {
        let mut e = env;
        while let Some(c) = e {
            if let Some(s) = c.shape.map(|s| self.context_shape(s)) {
                let body_started = |i: usize| s.kind != ContextKind::Function || !matches!(c.load(i).kind(), ValueKind::Uninit);
                if s.slot(name).is_some_and(|(i, n)| n.lexical && body_started(i)) {
                    return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
                }
                if s.kind == ContextKind::Function && c.extension.is_some() {
                    return Ok(());
                }
            }
            e = c.parent;
        }
        let target = self.var_scope(a, env);
        if !ScopeLocal::ptr_eq(target, a.context.global) {
            return Ok(());
        }
        if self.script_slot(a, name).is_some() {
            return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
        }
        let (existing, extensible) = {
            let g = target.borrow();
            (g.object().get_own(a.mc, name), !g.object().non_extensible())
        };
        match (existing, kind) {
            (None, _) if !extensible => Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot declare global {name}: the global object is not extensible"))),
            (Some(p), j8bytecode::EvalDeclaration::Function) if !p.configurable && (!p.writable || !p.enumerable || !matches!(p.slot, Slot::Data(_))) => {
                Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot redefine property: {name}")))
            }
            _ => Ok(()),
        }
    }

    fn declare_eval<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, value: Option<Value<'scope>>) -> Result<(), Error> {
        let mut e = env;
        while let Some(c) = e {
            if let Some(s) = c.shape.map(|s| self.context_shape(s)) {
                let body_started = |i: usize| s.kind != ContextKind::Function || !matches!(c.load(i).kind(), ValueKind::Uninit);
                if s.slot(name).is_some_and(|(i, n)| n.lexical && body_started(i)) {
                    return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
                }
                if s.kind == ContextKind::Function && c.extension.is_some() {
                    if let Some((i, n)) = s.slot(name)
                        && !n.lexical
                    {
                        if let Some(v) = value {
                            Env::set(c, a.mc, i, v);
                        }
                        return Ok(());
                    }
                    break;
                }
            }
            e = c.parent;
        }
        let target = self.var_scope(a, env);
        if ScopeLocal::ptr_eq(target, a.context.global) && self.script_slot(a, name).is_some() {
            return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
        }
        let existing = target.get_own(a.mc, name);
        match (existing, value) {
            (Some(_), None) => {}
            (Some(p), Some(v)) if !p.configurable => a.put_named(Value::Object(target), name, v, false)?,
            (_, v) => target.define(a.mc, name, Property { slot: Slot::Data(v.unwrap_or_default()), enumerable: true, writable: true, configurable: true }),
        }
        Ok(())
    }

    fn declare_globals<'scope>(&self, a: &mut Scope<'scope, '_>, base: u32, env: Option<JsEnv<'scope>>, decls: &[j8bytecode::GlobalDeclaration]) -> Result<(), Error> {
        for d in decls {
            let name = &*d.name;
            if self.script_slot(a, name).is_some() {
                return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
            }
            a.has_own_property(a.context.global, name.into())?;
            let (existing, extensible) = {
                let g = a.context.global.borrow();
                (g.object().get_own(a.mc, name), !g.object().non_extensible())
            };
            match existing {
                Some(p) if d.function.is_some() && !p.configurable && !(p.writable && p.enumerable && matches!(p.slot, Slot::Data(_))) => {
                    return Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot redefine property: {name}")));
                }
                None if !extensible => return Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot declare global {name}: the global object is not extensible"))),
                _ => {}
            }
        }
        for d in decls {
            let name = &*d.name;
            let global = a.context.global;
            let existing = global.get_own(a.mc, name);
            let value = d.function.map(|n| {
                let closure = Closure::new(FuncId(base + n), env);
                Value::Object(self.function_object(a, closure))
            });
            let fresh = Property { slot: Slot::Data(value.unwrap_or_default()), enumerable: true, writable: true, configurable: false };
            let prop = match (existing, value) {
                (None, _) => fresh,
                (Some(_), None) => continue,
                (Some(p), Some(_)) if p.configurable => fresh,
                (Some(p), Some(v)) => Property { slot: Slot::Data(v), ..p },
            };
            global.define(a.mc, name, prop);
        }
        Ok(())
    }

    fn script_context<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<Option<JsEnv<'scope>>, Error> {
        let Some(id) = self.function(main).body().scope else { return Ok(None) };
        let shape = self.context_shape(id);
        if shape.kind != ContextKind::Script {
            return Ok(None);
        }
        for n in &shape.names {
            let name = &*n.name;
            let restricted = a.get_own_property(a.context.global, name.into())?.is_some_and(|p| !p.configurable);
            if self.script_slot(a, name).is_some() || restricted {
                return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
            }
        }
        let env = Env::context(a.mc, shape.names.len(), Value::Uninit, None, Some(id), None).alloc(a.mc);
        a.context.script_contexts.update(a.mc, |v| {
            let mut v = v.clone();
            v.push(env);
            v
        });
        for n in &shape.names {
            a.context.script_scope.define(a.mc, &n.name, Property::data(Value::Undefined));
        }
        Ok(Some(env))
    }

    fn script_state<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<State<'scope>, Error> {
        let env = self.script_context(a, main)?;
        let this = Value::Object(a.context.global_this());
        let closure = Closure::new(main, env);
        let callee = Value::Object(self.function_object(a, closure));
        Ok(self.state_for(a, self.function(main), closure, callee, this, Args::Values(&[]), Opening::Call))
    }

    /// As [`Executor::run_script`], for a caller that keeps no values the collector cannot see.
    pub fn run_script_safe<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<Value<'scope>, Error> {
        self.run_script_from(a, main, true)
    }

    /// The compiled code of `f`, which is good while it is traced.
    pub fn code_of(&self, f: FuncId) -> Code {
        self.function(f).code()
    }

    /// The first function of the script that is running.
    pub fn running_script(&self) -> Option<u32> {
        self.frames().next().map(|(_, f)| unsafe { f.loaded.get() }.base)
    }

    /// Tells the running execution apart from the ones around it: 0 when none runs.
    pub fn activation(&self) -> usize {
        self.active.0.get().map_or(0, |running| running.as_ptr() as usize)
    }

    /// The owner of the objects that the running script makes.
    pub fn running_owner(&self) -> Option<u16> {
        self.active.0.get().map(|running| unsafe { running.as_ref() }.owner)
    }

    /// The script that evaluated the script `base`, or `base` itself.
    pub fn origin(&self, base: u32) -> u32 {
        self.origins.borrow().get(&base).copied().unwrap_or(base)
    }

    /// Remembers that the running script made `main` by `eval` or `Function`, for an embedder that asks where an import is from.
    fn remember_origin(&self, main: FuncId) {
        if let Some(running) = self.running_script() {
            let origin = self.origin(running);
            self.origins.borrow_mut().insert(main.0 - CodeUnit::MAIN, origin);
        }
    }

    pub fn run_script<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<Value<'scope>, Error> {
        self.run_script_from(a, main, false)
    }

    fn run_script_from<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId, safe: bool) -> Result<Value<'scope>, Error> {
        let st = self.script_state(a, main)?;
        self.safe_next.set(safe);
        self.execute(a, st, &mut None).map(Outcome::returned)
    }

    /// Finds the handler of an exception thrown by the running instruction: the exception goes into the handler's
    /// register. False when no frame of this execution catches it.
    fn unwind<'scope>(st: &mut State<'scope>, v: Value<'scope>) -> bool {
        loop {
            let Some(f) = st.frames.last_mut() else { return false };
            let loaded = unsafe { f.loaded.get() };
            if let Some(h) = loaded.bytecode().handler_at(u32::try_from(f.insn).unwrap_or(u32::MAX)) {
                f.pc = h.handler as usize;
                let r = f.base + usize::try_from(h.context).unwrap_or(0);
                st.regs[r] = v;
                return true;
            }
            if st.pop_frame().is_none() {
                return false;
            }
        }
    }

    fn execute<'scope>(&self, a: &mut Scope<'scope, '_>, mut st: State<'scope>, budget: &mut Option<usize>) -> Result<Outcome<'scope>, Error> {
        match self.execute_in(a, &mut st, budget) {
            Ok(None) => Ok(Outcome::Paused(Box::new(st))),
            r => {
                self.recycle(a, st);
                r.map(|v| Outcome::Return(v.expect("an outcome")))
            }
        }
    }

    /// Runs `st` until its bottom frame returns; `None` if it paused before that.
    fn execute_in<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Option<usize>) -> Result<Option<Value<'scope>>, Error> {
        if self.debug.is_some() {
            self.debug_new_code(a);
        }
        st.outer = self.depth.get();
        let _depth = self.at_depth(st.outer);
        let _raw = (budget.is_none() && !self.safe_next.take()).then(|| self.raw_frame(a.stop));
        let running = Running { state: NonNull::from(&*st).cast(), owner: a.mc.owner(), outer: self.active.0.get() };
        self.active.0.set(Some(NonNull::from(&running)));
        let mut b = Budget::new(a.stop, *budget);
        // What the code around a nested execution owes is for that code to pay: each callback of a sort would count it again
        let around = if budget.is_none() { self.owed.take() } else { 0 };
        let open = self.meter.as_ref().map_or(0, |m| m.open().get());
        if let Some(m) = &self.meter {
            m.open().set(open.saturating_add(around));
        }
        let r = self.run_out(a, st, &mut b, Ok(Flow::Turn));
        self.active.0.set(running.outer);
        if !matches!(r, Ok(None)) {
            if running.outer.is_none() && !self.fresh.borrow().pending.is_empty() {
                self.forget_trees();
            }
            // To test that functions can be compiled again.
            #[cfg(feature = "forget-code")]
            if running.outer.is_none() && self.raw.get() <= usize::from(_raw.is_some()) {
                // SAFETY: nothing runs any more.
                unsafe { self.forget_code() };
            }
        }
        if let Some(m) = &self.meter {
            m.open().set(open);
        }
        b.settle();
        self.owe(b.unpaid().saturating_add(around));
        *budget = b.remaining();
        r
    }

    /// As [`Self::execute_in`], from what the last instruction came to.
    fn run_out<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>, last: Result<Flow<'scope>, Error>) -> Result<Option<Value<'scope>>, Error> {
        let mut r = match last {
            Ok(Flow::Next | Flow::Frame | Flow::Turn) => self.run(a, st, budget),
            Ok(Flow::Pause) => Ok(None),
            Ok(Flow::Done(o)) => Ok(Some(o)),
            Err(e) => Err(e),
        };
        loop {
            // A limit that was passed where there was no scope to throw in.
            match r.map_err(|e| if matches!(e, Error::Range(_)) { a.raise(e) } else { e }) {
                Ok(None | Some(Outcome::Paused(_))) if budget.terminated => return Err(Error::Terminated),
                Ok(v) => return Ok(v.map(Outcome::returned)),
                Err(Error::Exception) => {
                    let reported = self.debug.is_none() || a.mc.rethrown();
                    let v = a.take_exception();
                    if !reported {
                        self.debug_throw(a, v, st.level());
                    }
                    if !Self::unwind(st, v) {
                        return Err(a.rethrow(v));
                    }
                }
                Err(e) => return Err(e),
            }
            r = self.run(a, st, budget);
        }
    }

    fn run<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>) -> Result<Option<Outcome<'scope>>, Error> {
        loop {
            if budget.tick <= 0 {
                self.sample(st);
            }
            if self.halts(a, budget) == Halt::Pause {
                return Ok(None);
            }
            if Self::at_the_end(st) && self.tier.is_none() {
                self.drop_done(st);
            }
            // A collection may move the code: everything below is reloaded after one.
            if self.tier.is_some() && st.f().pc == 0 && self.tier_enter(a, st, budget)? {
                continue;
            }
            let generation = a.mc.generation();
            let loaded: &Loaded = unsafe { st.f().loaded.get() };
            let prepared = loaded.prepared();
            if self.tier.is_some() {
                prepared.record_types(loaded.bytecode());
            }
            let insns = &loaded.bytecode().insns;
            // Handlers go straight to that of the next instruction only if they are given the code: a debugger is asked before each.
            let given = if self.debug.is_some() { &[][..] } else { &insns[..] };
            let mut core = interp::Core { exe: self, a: &mut *a, budget: &mut *budget, generation, machine: None };
            loop {
                let f = st.f_mut();
                let at = f.pc;
                f.insn = at;
                f.pc = at + 1;
                let Some(&w) = insns.get(at) else { return Err(core.a.throw(ErrorKind::Syntax, "ran past the end of the code")) };
                if self.debug.is_some() && prepared.is_armed(at) {
                    self.debug_break(core.a, st, st.level(), false);
                }
                core.budget.tick -= 1;
                let Some(h) = prepared.handlers.get(at).map(|h| h.get().handler()) else { unreachable!("one handler per instruction") };
                let (f, window) = st.place();
                match h(&mut core, st, prepared, w, f, window, given)? {
                    Flow::Next if core.a.mc.generation() == generation => {}
                    Flow::Next | Flow::Frame | Flow::Turn => break,
                    Flow::Pause => return Ok(None),
                    Flow::Done(o) => return Ok(Some(o)),
                }
            }
        }
    }

    /// Notes `n` bytecode instructions, or work worth as many, for the running execution to pay at its next check.
    #[inline]
    pub fn owe(&self, n: usize) {
        self.owed.set(self.owed.get().saturating_add(n));
    }

    /// Whether so much is owed that machine code, which looks only when its own budget is spent, should look now.
    #[inline]
    pub fn owes_much(&self) -> bool {
        self.owed.get() >= CHECK_STEPS
    }

    /// Whether another frame may run without a look at the budget and the stop flags, and without a tier or a debugger that wants to know.
    #[inline]
    fn goes_on(&self, a: &Scope<'_, '_>, st: &State<'_>, budget: &mut Budget<'_>) -> bool {
        if self.owed.get() != 0 || budget.tick <= 0 {
            self.top_up(a, st, budget);
        }
        budget.tick > 0 && !budget.interrupted && self.tier.is_none() && self.debug.is_none() && !Self::at_the_end(st)
    }

    /// Charges what is owed, and takes the next steps if there are none and nobody wants the execution to stop: the machine code of all functions that wait
    /// would have to be left to look at that elsewhere.
    #[inline]
    fn top_up(&self, a: &Scope<'_, '_>, st: &State<'_>, budget: &mut Budget<'_>) {
        self.charge_owed(a, budget);
        if budget.tick <= 0 && !budget.interrupted && !budget.stop.is_set() {
            self.sample(st);
            budget.grant();
        }
    }

    #[inline]
    fn halts(&self, a: &mut Scope<'_, '_>, budget: &mut Budget<'_>) -> Halt {
        self.charge_owed(a, budget);
        while budget.interrupted || budget.spent() {
            if !core::mem::take(&mut budget.interrupted) {
                return Halt::Pause;
            }
            self.serve_interrupts(a);
            // A collection takes blocks of its own, which under a small threshold makes the next one due at once: run on before serving that one,
            // unless the heap is still over its limit, which stops the code here
            if self.serve_collect(a) && !a.stop.is_terminating() {
                return if budget.grant() { Halt::Pause } else { Halt::Collected };
            }
        }
        Halt::Go
    }

    /// Charges what is owed, and asks the meter when an execution without a slice is due to.
    #[inline]
    fn charge_owed(&self, a: &Scope<'_, '_>, budget: &mut Budget<'_>) {
        budget.charge(self.owed.take());
        if budget.tick <= 0 && budget.left.is_none() {
            self.nested_check(a, budget);
        }
    }

    /// An execution inside another has no slice that ends: its use is compared with the units left as it goes.
    #[cold]
    fn nested_check(&self, a: &Scope<'_, '_>, budget: &mut Budget<'_>) {
        if let Some(m) = &self.meter {
            let used = budget.unpaid();
            m.open().set(m.open().get().saturating_add(used - budget.opened));
            budget.opened = used;
            m.check(a.stop, || a.heap_used(), 0, false);
        }
    }

    /// Pays for `n` instructions of code that is on the native stack until it returns, and asks the meter when they were the last.
    pub fn owe_nested(&self, a: &Scope<'_, '_>, n: usize) {
        self.owe(n);
        if let Some(m) = &self.meter {
            m.check(a.stop, || a.heap_used(), self.owed.get(), false);
        }
    }

    /// Keeps the collector from running while the caller holds values it cannot see.
    pub fn raw_frame<'e>(&'e self, stop: &'e j8framework::Termination) -> RawFrame<'e> {
        self.raw.set(self.raw.get() + 1);
        RawFrame { raw: &self.raw, deferred: &self.deferred, stop }
    }

    fn serve_collect(&self, a: &mut Scope<'_, '_>) -> bool {
        if !a.stop.take_collect() {
            return false;
        }
        if self.raw.get() > 0 {
            let words = self.held_words.get().and_then(|find| {
                let places = a.mc.places();
                find(&|address| places.has(address))
            });
            let Some(words) = words else {
                self.deferred.set(true);
                a.defer_heap_limit();
                return false;
            };
            a.mc.keep_words(words);
            return self.collect_at_safepoint(a, Collecting::Beneath);
        }
        self.collect_at_safepoint(a, Collecting::Due)
    }

    fn collect_in_native<'scope>(&self, a: &mut Scope<'scope, '_>, held: &mut [Value<'scope>]) -> bool {
        if !self.collectible.get() || self.raw.get() > 0 {
            return false;
        }
        let mark = a.handles.len();
        a.handles.extend_from_slice(held);
        a.stop.take_collect();
        self.collect_at_safepoint(a, Collecting::All);
        held.copy_from_slice(&a.handles[mark..mark + held.len()]);
        a.handles.truncate(mark);
        true
    }

    /// Whether no script runs, and no Rust code of the engine's own.
    pub fn is_idle(&self) -> bool {
        self.raw.get() == 0 && self.active.0.get().is_none()
    }

    /// Collects the heap, and gives what is free back to the system, for an embedder that keeps what it holds rooted: not while a script waits for Rust code of
    /// the engine's own (false then), whose values the collector does not see.
    pub fn collect_for_host(&self, a: &mut Scope<'_, '_>) -> bool {
        let idle = self.is_idle();
        idle && {
            // SAFETY: nothing runs. Embedders that call this do not pause executions.
            unsafe { self.forget_code() };
            a.stop.take_collect();
            self.collect_at_safepoint(a, Collecting::Shrink)
        } || !idle && self.collect_in_native(a, &mut [])
    }

    /// Collects the heap before that is due, for an embedder that has nothing to do and keeps what it holds rooted. Returns false while anything runs.
    pub fn collect_early(&self, a: &mut Scope<'_, '_>) -> bool {
        self.is_idle() && {
            a.stop.take_collect();
            self.collect_at_safepoint(a, Collecting::Beneath)
        }
    }

    fn collect_at_safepoint<'scope>(&self, a: &mut Scope<'scope, '_>, what: Collecting) -> bool {
        let mut states: Vec<NonNull<State<'scope>>> = Vec::new();
        let mut at = self.active.0.get();
        while let Some(running) = at {
            let running = unsafe { running.as_ref() };
            states.push(running.state.cast());
            at = running.outer;
        }
        let pending = a.mc.take_exception();
        let mut values: Vec<Value<'scope>> = Vec::new();
        for st in &states {
            let st = unsafe { st.as_ref() };
            values.extend_from_slice(&st.regs);
            values.extend_from_slice(&st.side);
            values.push(st.message);
        }
        values.extend_from_slice(&a.handles);
        values.push(a.new_target);
        values.push(pending.unwrap_or(Value::Undefined));
        let context = a.mc.stash::<j8framework::ContextBrand>(a.context);
        let codes: Box<[Code]> = states.iter().flat_map(|st| unsafe { st.as_ref() }.frames.iter().map(|f| f.loaded.0)).collect();
        let codes = a.mc.stash::<FrameCodesBrand>(a.mc.alloc(FrameCodes(codes)));
        let used = self.hold_roots(a, &values);
        let answers = a.stop.take_reclaim();
        let heap_limit = a.heap_limit_pending();
        let full = a.stop.take_full_collect() | (what == Collecting::All) | heap_limit | answers.is_some();
        let release_trees = matches!(what, Collecting::Shrink) || heap_limit || answers.is_some();
        if release_trees {
            // Sanderling: only drop retained Tree 0 ASTs on `Shrink`, heap-limit pressure, or
            // explicit reclaim so routine non-pressure GCs during page load preserve Tree 0.
            self.release_retained_trees(false);
        }
        let collected = if what == Collecting::Shrink {
            unsafe { a.mc.shrink_here() };
            true
        } else if full {
            unsafe { a.mc.collect_full_here() };
            true
        } else if what == Collecting::Beneath {
            unsafe { a.mc.collect_whole_here() };
            true
        } else if self.unseen_writes.get() {
            unsafe { a.mc.collect_all_if_needed() }
        } else {
            unsafe { a.mc.collect_here() }
        };
        let cells = self.root_cells(a);
        let mut back = cells.0.iter().map(j8framework::ValueCell::get);
        for st in &mut states {
            let st = unsafe { st.as_mut() };
            for (r, v) in st.regs.iter_mut().chain(st.side.iter_mut()).zip(&mut back) {
                *r = v;
            }
            st.message = back.next().unwrap_or_default();
        }
        for h in &mut a.handles {
            *h = back.next().unwrap_or_default();
        }
        a.new_target = back.next().unwrap_or_default();
        let thrown = back.next().unwrap_or_default();
        for c in &cells.0[..used] {
            c.set(a.mc, Value::Undefined);
        }
        if pending.is_some() {
            let _ = a.mc.raise(thrown);
        }
        a.context = a.mc.fetch(&context);
        drop(codes);
        a.recheck_heap_limit();
        if collected {
            a.settle_heap_room(answers.is_some());
            if release_trees {
                // Sanderling: prune any pending scripts whose `main` was collected before running.
                self.release_retained_trees(true);
            }
        }
        for answer in answers.into_iter().flatten() {
            answer();
        }
        collected
    }

    fn root_cells<'scope>(&self, a: &Scope<'scope, '_>) -> j8framework::ScopeLocal<'scope, RootCells<'scope>> {
        let roots = self.roots.borrow();
        let Some(g) = roots.as_ref() else { unreachable!("cells held before collecting") };
        a.mc.fetch(g)
    }

    fn hold_roots<'scope>(&self, a: &Scope<'scope, '_>, values: &[Value<'scope>]) -> usize {
        let fits = self.roots.borrow().as_ref().is_some_and(|g| a.mc.fetch(g).0.len() >= values.len());
        if !fits {
            let n = values.len().next_power_of_two().max(MIN_ROOT_CELLS);
            let cells = RootCells((0..n).map(|_| j8framework::ValueCell::new(Value::Undefined)).collect());
            *self.roots.borrow_mut() = Some(a.mc.stash::<RootsBrand>(a.mc.alloc(cells)));
        }
        let cells = self.root_cells(a);
        for (c, v) in cells.0.iter().zip(values) {
            c.set(a.mc, *v);
        }
        values.len()
    }

    /// After a call that returned without opening a frame (a native, or a tier): when the stop flags are set, the
    /// call may have made a collection due that the next allocation needs, so leave the step loop and poll now.
    #[inline]
    fn served<'scope>(budget: &mut Budget<'_>, r: Result<Flow<'scope>, Error>) -> Result<Flow<'scope>, Error> {
        match r {
            Ok(Flow::Next) if budget.poll_soon() => Ok(Flow::Frame),
            r => r,
        }
    }

    /// The most values that a list may have to be passed in registers.
    const LISTED: usize = 256;

    /// Puts the elements of `list` in the registers from `first` on, and gives how many. None, and nothing is done, if reading them could show, or if
    /// there are too many of them or not so many registers before `limit`.
    fn place_list<'scope>(regs: &mut Vec<Value<'scope>>, first: usize, list: Value<'scope>, limit: usize) -> Option<usize> {
        let o = list.as_object().filter(|o| o.is_array() && o.sparse_length() == 0)?;
        let elements = o.elements();
        let n = elements.len();
        if n > Self::LISTED || first + n > limit {
            return None;
        }
        if regs.len() < first + n {
            regs.resize(first + n, Value::Undefined);
        }
        let run = elements.run(0);
        for (i, r) in regs[first..first + n].iter_mut().enumerate() {
            *r = run.and_then(|run| run.get(elements, i)).or_else(|| elements.get(i))?;
        }
        Some(n)
    }

    /// Has the call in the window at `base` go to the function that it is for in the end, if that is called by `Function.prototype.call`, `apply` or
    /// `Reflect.apply`, or bound: gives the number of its arguments. None if it is a call of none of these, or one that takes more. No register
    /// from `limit` on is used.
    fn unwrap_call<'scope>(regs: &mut Vec<Value<'scope>>, base: usize, mut argc: usize, limit: usize) -> Option<usize> {
        use j8framework::Forward;
        let first = base + 2;
        let mut found = None;
        while let Some(o) = regs[base].as_object() {
            if let Some(n) = o.native() {
                let of = |regs: &[Value<'scope>], i: usize| if i < argc { regs[first + i] } else { Value::Undefined };
                let (target, this) = match n.forward {
                    Forward::No => break,
                    Forward::Call | Forward::Apply => (regs[base + 1], of(regs, 0)),
                    Forward::Reflect => (of(regs, 0), of(regs, 1)),
                };
                if !target.as_object().is_some_and(|o| o.is_callable()) {
                    break;
                }
                let list = match n.forward {
                    Forward::Apply => Some(of(regs, 1)),
                    Forward::Reflect => Some(of(regs, 2)),
                    _ => None,
                };
                argc = match list {
                    None => {
                        // One by one: they are few, and a call that copies them takes longer.
                        for i in first + 1..first + argc {
                            regs[i - 1] = regs[i];
                        }
                        argc.saturating_sub(1)
                    }
                    Some(list) if n.forward == Forward::Apply && list.is_nullish() => 0,
                    Some(list) => match Self::place_list(regs, first, list, limit) {
                        Some(n) => n,
                        None => break,
                    },
                };
                (regs[base], regs[base + 1]) = (target, this);
            } else if o.closure().is_some() {
                break;
            } else if let Some((target, this)) = o.bound_to() {
                (regs[base], regs[base + 1]) = (target, this);
            } else if let ObjectKind::Bound(b) = &o.borrow().kind {
                let more = b.args.len();
                let end = first + more + argc;
                if more > Self::LISTED || end > limit {
                    break;
                }
                if more > 0 {
                    if regs.len() < end {
                        regs.resize(end, Value::Undefined);
                    }
                    regs.copy_within(first..first + argc, first + more);
                    regs[first..first + more].copy_from_slice(&b.args);
                }
                (regs[base], regs[base + 1]) = (b.target, b.this);
                argc += more;
            } else {
                break;
            }
            found = Some(argc);
        }
        found
    }

    /// What a function of the engine gives that has a quick way for these arguments, which are in the registers from `first` on.
    #[inline]
    fn quickly<'scope>(a: &mut Scope<'scope, '_>, st: &State<'scope>, callee: Value<'scope>, this: Value<'scope>, first: usize, count: usize) -> Option<Value<'scope>> {
        let quick = callee.as_object().filter(|&o| !a.is_elsewhere(o))?.native()?.quick?;
        quick(a, this, &st.regs[first..first + count])
    }

    /// Calls `callee` with the window at `base`; the result goes to `ret`.
    fn call_from<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        base: usize,
        ret: usize,
    ) -> Result<Flow<'scope>, Error> {
        let elsewhere = callee.as_object().is_some_and(|o| a.is_elsewhere(o));
        let native = callee.as_object().and_then(|o| o.native());
        if !elsewhere
            && let Args::Regs { first, count } = args
            && let Some(quick) = native.and_then(|n| n.quick)
            && let Some(v) = quick(a, this, &st.regs[first..first + count])
        {
            st.regs[ret] = v;
            return Ok(Flow::Next);
        }
        let level = Self::within(a, st.level() + 1)?;
        let named = callee;
        let (mut callee, mut this, mut args) = (callee, this, args);
        if let Args::Regs { first, count } = args
            && first == base + 2
            && native.is_none_or(|n| n.forward != j8framework::Forward::No)
            && callee.as_object().is_some_and(|o| o.closure().is_none())
        {
            (st.regs[base], st.regs[base + 1]) = (callee, this);
            if let Some(count) = Self::unwrap_call(&mut st.regs, base, count, usize::MAX) {
                (callee, this, args) = (st.regs[base], st.regs[base + 1], Args::Regs { first, count });
            }
        }
        // It may be another function than before.
        if let Some(closure) = callee.as_object().filter(|&o| !a.is_elsewhere(o)).and_then(|o| o.closure()) {
            let loaded = self.code(&closure);
            if let Args::Regs { first, count } = args
                && first == base + 2
                && self.open_in_place(a, st, loaded, closure.func, callee, this, count, Opening::Call, base, ret)
            {
                return Ok(Flow::Turn);
            }
            if !loaded.class_constructor {
                let next = self.open(a, st, loaded, closure, callee, this, args, Opening::Call, base, ret);
                st.frames.push(next);
                return Ok(Flow::Turn);
            }
        }
        if let Some(o) = callee.as_object()
            && let Some(n) = o.native()
            && n.forward == j8framework::Forward::No
            && let Args::Regs { first, count } = args
        {
            if let Some(twin) = n.twin.filter(|_| !a.is_elsewhere(o)) {
                if first == base + 2
                    && let Some((function, given)) = self.twin_for(a, twin, this, &st.regs[first..first + count])
                    && let Some(closure) = function.as_object().and_then(|o| o.closure())
                {
                    st.regs.resize(st.regs.len().max(first + given.len()), Value::Undefined);
                    st.regs[first..first + given.len()].copy_from_slice(&given);
                    if self.open_in_place(a, st, self.code(&closure), closure.func, function, this, given.len(), Opening::Call, base, ret) {
                        return Ok(Flow::Turn);
                    }
                    // It is as it was but for the arguments, which are more now.
                    let next = self.open(a, st, self.code(&closure), closure, function, this, Args::Regs { first, count: given.len() }, Opening::Call, base, ret);
                    st.frames.push(next);
                    return Ok(Flow::Turn);
                }
                self.native_at(a, level, Value::Undefined, |a| self.want_twins(a, &st.regs[first..first + count]));
            }
            st.regs[ret] = self.native_at(a, level, Value::Undefined, |a| a.at_home_of(o, |a| (n.f)(a, this, &st.regs[first..first + count])))?;
            return Ok(Flow::Next);
        }
        if let Some(o) = callee.as_object()
            && let Some((f, _)) = o.native_closure()
            && let Args::Regs { first, count } = args
        {
            st.regs[ret] = self.native_at(a, level, Value::Undefined, |a| a.at_home_of(o, |a| f(a, o, this, &st.regs[first..first + count])))?;
            return Ok(Flow::Next);
        }
        if !a.is_callable(named)
            && let Some(name) = self.called_name(st)
        {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{name} is not a function")));
        }
        match self.resolve(a, &st.regs, callee, this, args, level)? {
            Callee::Closure { closure, callee, this, args } => {
                let next = self.open(a, st, self.code(&closure), closure, callee, this, args.args(), Opening::Call, base, ret);
                st.frames.push(next);
                Ok(Flow::Turn)
            }
            Callee::Done(v) => {
                st.regs[ret] = v;
                Ok(Flow::Next)
            }
        }
    }

    /// What the source calls the function that the running instruction calls.
    fn called_name(&self, st: &State<'_>) -> Option<alloc::string::String> {
        let f = st.f();
        // SAFETY: the code of a frame lives as long as that.
        let loaded = unsafe { f.loaded.get() };
        let w = *self.bytecode_of(loaded).insns.get(f.insn)?;
        if w.op() == Some(Op::CallGlobal) {
            return Some(Self::name_at(loaded, usize::from(w.d())).into());
        }
        self.source_name(st, naming::called)
    }

    /// What `read` finds in the source at the place of the running instruction. What the compiler adds by itself has no place of its own.
    fn source_name(&self, st: &State<'_>, read: fn(&str, usize) -> Option<alloc::string::String>) -> Option<alloc::string::String> {
        let f = st.f();
        // SAFETY: the code of a frame lives as long as that.
        let loaded = unsafe { f.loaded.get() };
        let at = u32::try_from(f.insn).ok()?;
        let place = self.bytecode_of(loaded).position_at(at).filter(|p| p.offset == at)?;
        read(&loaded.script()?.text.read(), place.source as usize)
    }

    /// The iterator of `v`, which the running instruction asks for.
    fn iterator_of<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        a.iterator_object_or(v, || self.source_name(st, naming::whole))
    }

    /// Constructs `callee` with the window at `base`; the result goes to `ret`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a construction")]
    fn construct_from<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        callee: Value<'scope>,
        args: Args<'_, 'scope>,
        new_target: Value<'scope>,
        base: usize,
        ret: usize,
    ) -> Result<Flow<'scope>, Error> {
        let level = Self::within(a, st.level() + 1)?;
        if let Args::Regs { first, count } = args
            && first == base + 2
            && let Some(closure) = callee.as_object().filter(|&o| !a.is_elsewhere(o)).and_then(|o| o.closure())
        {
            let loaded = self.code(&closure);
            if (loaded.constructs || loaded.class_constructor) && loaded.prepared.get().is_some() {
                let this = if loaded.derived { Value::Uninit } else { Value::Object(self.create_this(a, loaded, new_target)?) };
                if self.open_in_place(a, st, loaded, closure.func, callee, this, count, Opening::Construct(new_target), base, ret) {
                    return Ok(Flow::Turn);
                }
                unreachable!("a function that ran before");
            }
        }
        if !a.is_constructor(callee)
            && let Some(name) = self.source_name(st, naming::constructed)
        {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{name} is not a constructor")));
        }
        let args = match args {
            Args::Values(v) => v.to_vec(),
            Args::Regs { first, count } => st.regs[first..first + count].to_vec(),
        };
        match self.prepare(a, st, callee, args, new_target, level, base, ret, true)? {
            Prepared::Frame(next) => {
                st.frames.push(next);
                Ok(Flow::Turn)
            }
            Prepared::Done(v) => {
                st.regs[ret] = v;
                Ok(Flow::Next)
            }
        }
    }

    fn constant<'scope>(a: &Scope<'scope, '_>, c: &Constant) -> Value<'scope> {
        match c {
            Constant::Number(x) => Value::Number(*x),
            Constant::String(s) => a.string(s).into(),
            Constant::Utf16(u) => a.string_units(u).into(),
            Constant::BigInt(digits) => a.bigint(Scope::parse_bigint(digits).unwrap_or_default()),
            Constant::AsyncIteratorSymbol => a.context.symbols.async_iterator.into(),
            _ => Value::Undefined,
        }
    }

    fn literal<'scope>(a: &Scope<'scope, '_>, v: &LiteralValue) -> Value<'scope> {
        match v {
            LiteralValue::Number(x) => Value::Number(*x),
            LiteralValue::String(s) => a.string(s).into(),
            LiteralValue::Bool(b) => Value::Bool(*b),
            LiteralValue::Null => Value::Null,
            LiteralValue::Undefined | LiteralValue::Hole => Value::Undefined,
        }
    }

    fn name_at(loaded: &Loaded, k: usize) -> &str {
        Self::text_in(loaded.bytecode(), k)
    }

    fn text_in(code: &j8bytecode::Code, k: usize) -> &str {
        match code.constants.get(k) {
            Some(Constant::String(s)) => s,
            _ => "",
        }
    }

    fn spread<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        a.to_list(v)
    }

    /// The `arguments` object of the running frame; a sloppy one aliases the parameters held in `env`.
    fn arguments<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, env: Option<JsEnv<'scope>>, strict: bool) -> Result<Value<'scope>, Error> {
        let f = st.f();
        let args = f.args(&st.side);
        let callee = f.closure(&st.regs);
        let outer = callee.as_object().and_then(|o| o.closure()).and_then(|c| c.env);
        let map = if strict { None } else { self.arguments_map(env, outer, args.len()) };
        let o = a.arguments_object(map, &args, (!strict).then_some(callee));
        Ok(o.into())
    }

    fn arguments_map<'scope>(&self, env: Option<JsEnv<'scope>>, outer: Option<JsEnv<'scope>>, count: usize) -> Option<j8framework::ArgumentsMap<'scope>> {
        let env = env.filter(|e| outer.is_none_or(|o| !ScopeLocal::ptr_eq(*e, o)))?;
        let shape = self.context_shape(env.shape?);
        if shape.kind != ContextKind::Function {
            return None;
        }
        let mut slots = alloc::vec![None; count];
        for (k, n) in shape.names.iter().enumerate() {
            if let Some(p) = n.parameter
                && let Some(s) = slots.get_mut(usize::from(p))
            {
                *s = u16::try_from(k).ok();
            }
        }
        slots.iter().any(Option::is_some).then_some(j8framework::ArgumentsMap { env, slots })
    }

    fn define_class<'scope>(a: &mut Scope<'scope, '_>, b: &j8bytecode::ClassBoilerplate, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        use j8bytecode::MemberKind as M;
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        let Some(ctor) = arg(1).as_object() else { unreachable!("a class constructor") };
        let (proto_parent, ctor_parent) = a.class_heritage(arg(2))?;
        ctor.set_proto(a.mc, Some(ctor_parent));
        let proto = ObjectData { proto: proto_parent, ..ObjectData::default() }.alloc(a.mc);
        ctor.define(a.mc, "prototype", Property { slot: Slot::Data(proto.into()), enumerable: false, writable: false, configurable: false });
        proto.define(a.mc, "constructor", Property::hidden(ctor.into()));
        let mut next = 3;
        for m in &b.members {
            let key = match &m.name {
                Some(n) => Value::from(a.string(n)),
                None => {
                    next += 1;
                    arg(next - 1)
                }
            };
            if m.kind == M::Field {
                continue;
            }
            let Some(fo) = arg(next).as_object() else { unreachable!("a member function") };
            next += 1;
            let target = if m.statik { ctor } else { proto };
            let prefix = match m.kind {
                M::Getter => Some("get"),
                M::Setter => Some("set"),
                M::Method | M::Field => None,
            };
            if m.name.is_none() {
                a.set_function_name(fo, key, prefix)?;
            }
            match m.kind {
                M::Getter | M::Setter => a.define_accessor_keyed(target, key, fo, m.kind == M::Setter, false)?,
                M::Method | M::Field => a.define_keyed(target, key, Property::hidden(fo.into()))?,
            }
        }
        Ok(proto.into())
    }

    #[inline]
    fn coroutine<'scope, T>(co: JsObject<'scope>, read: impl FnOnce(&j8framework::Coroutine<'scope>) -> T) -> T {
        co.on_coroutine(read).expect("a generator object")
    }

    #[inline]
    fn coroutine_mut<'scope, T>(a: &Scope<'scope, '_>, co: JsObject<'scope>, write: impl FnOnce(&mut j8framework::Coroutine<'scope>) -> T) -> T {
        co.on_coroutine_mut(a.mc, write).expect("a generator object")
    }

    fn intrinsic<'scope>(&self, a: &mut Scope<'scope, '_>, i: Intrinsic, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        match i {
            Intrinsic::CopyDataProperties => {
                if let Some(t) = arg(0).as_object() {
                    a.copy_data(t, arg(1), &[])?;
                }
                Ok(arg(0))
            }
            Intrinsic::CopyDataPropertiesWithExcludedPropertiesOnStack => {
                let src = arg(0);
                if src.is_nullish() {
                    return Err(a.throw(ErrorKind::Type, "Cannot destructure 'undefined' or 'null'"));
                }
                let exclude = args.iter().skip(1).map(|&k| a.to_property_key(k)).collect::<Result<Vec<_>, _>>()?;
                let ob = a.object();
                a.copy_data(ob, src, &exclude)?;
                Ok(ob.into())
            }
            Intrinsic::CreateJSGeneratorObject => {
                let closure = arg(0);
                let asynchronous = closure.as_object().is_some_and(|o| matches!(&o.borrow().kind, ObjectKind::Function(c) if self.function(c.func).asynchronous));
                let proto = match a.get_named(closure, "prototype")?.as_object() {
                    Some(p) => p,
                    None if asynchronous => a.context.async_generator_proto,
                    None => a.context.generator_proto,
                };
                let co = j8framework::Coroutine::new(closure, None, asynchronous);
                Ok(ObjectData { kind: ObjectKind::Coroutine(Box::new(co)), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into())
            }
            Intrinsic::AsyncFunctionEnter => {
                // The function's generator object: it is one from its first wait on.
                Ok(a.new_async_promise(arg(0)).into())
            }
            Intrinsic::AsyncFunctionAwait => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                a.prepare_to_wait(co);
                a.await_value(arg(1), co)?;
                Ok(co.into())
            }
            Intrinsic::AsyncFunctionResolve | Intrinsic::AsyncFunctionReject => {
                let Some(promise) = arg(0).as_object() else { unreachable!("an async function's promise") };
                if i == Intrinsic::AsyncFunctionResolve {
                    a.resolve_promise(promise, arg(1))?;
                } else {
                    a.reject_promise(promise, arg(1));
                }
                Ok(promise.into())
            }
            Intrinsic::CreateAsyncFromSyncIterator => {
                let iterator = arg(0);
                let next = a.get_named(iterator, "next")?;
                let rec = j8framework::IterRecord { iterator, next };
                Ok(ObjectData { kind: ObjectKind::AsyncFromSyncIterator(rec), proto: Some(a.context.async_from_sync_iterator_proto), ..ObjectData::default() }.alloc(a.mc).into())
            }
            Intrinsic::GeneratorGetResumeMode => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                Ok(Self::resume_mode(co))
            }
            Intrinsic::AsyncGeneratorAwait | Intrinsic::AsyncGeneratorYieldWithAwait => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let v = arg(1);
                let waiting = if i == Intrinsic::AsyncGeneratorAwait { j8framework::Waiting::Await(v) } else { j8framework::Waiting::Yield(v) };
                Self::coroutine_mut(a, co, |c| c.waiting = waiting);
                Ok(Value::Undefined)
            }
            Intrinsic::AsyncGeneratorResolve | Intrinsic::AsyncGeneratorReject => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let v = arg(1);
                let settlement = if i == Intrinsic::AsyncGeneratorResolve { j8framework::Settlement::Resolved(v) } else { j8framework::Settlement::Rejected(v) };
                Self::coroutine_mut(a, co, |c| {
                    if !matches!(c.settlement, j8framework::Settlement::Rejected(_)) {
                        c.settlement = settlement;
                    }
                });
                Ok(Value::Undefined)
            }
            Intrinsic::GeneratorYieldResult => Ok(Self::yield_result(a, arg(0), arg(1))),
            Intrinsic::GeneratorClose => {
                if let Some(co) = arg(0).as_object() {
                    Self::coroutine_mut(a, co, |c| c.state = j8framework::CoroutineState::Completed);
                }
                Ok(Value::Undefined)
            }
            other @ Intrinsic::GetImportMetaObject => Err(a.throw(ErrorKind::Syntax, &alloc::format!("intrinsic {other:?} is not supported yet"))),
        }
    }

    /// Runtime function `rt`. A function that needs the scope chain gets its context as an argument.
    #[expect(clippy::too_many_lines, reason = "one arm per runtime function")]
    fn runtime<'scope>(&self, a: &mut Scope<'scope, '_>, loaded: &Loaded, rt: Runtime, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        let text = |a: &mut Scope<'scope, '_>, v: Value<'scope>| -> Result<alloc::string::String, Error> { Ok(alloc::string::String::from(&**a.to_string(v)?)) };
        if let Some(i) = Self::inline(rt) {
            return if i == Intrinsic::GetImportMetaObject { self.import_meta(a, loaded.base) } else { self.intrinsic(a, i, args) };
        }
        match rt {
            Runtime::DeclareGlobals => {
                let decls = loaded
                    .bytecode()
                    .constants
                    .iter()
                    .find_map(|c| match c {
                        Constant::Declarations(d) => Some(d.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let env = arg(1).as_object().and_then(|o| o.closure()).and_then(|c| c.env);
                self.declare_globals(a, loaded.base, env, &decls)?;
                Ok(Value::Undefined)
            }
            Runtime::DeclareEvalVar => {
                let name = text(a, arg(0))?;
                #[expect(clippy::cast_possible_truncation, reason = "a small integer the compiler wrote")]
                let check = arg(1).as_number().and_then(|n| j8bytecode::EvalDeclaration::try_from(n as i32).ok());
                let env = arg(2).as_context();
                match check {
                    Some(kind) => self.check_eval(a, env, &name, kind)?,
                    None => self.declare_eval(a, env, &name, None)?,
                }
                Ok(Value::Undefined)
            }
            Runtime::DeclareEvalFunction => {
                let name = text(a, arg(0))?;
                self.declare_eval(a, arg(2).as_context(), &name, Some(arg(1)))?;
                Ok(Value::Undefined)
            }
            Runtime::ResolveReference => {
                let name = text(a, arg(0))?;
                self.resolve_reference(a, arg(1).as_context(), &name)
            }
            Runtime::LoadReference => {
                let name = text(a, arg(1))?;
                self.load_reference(a, arg(0), &name, arg(2) == Value::Bool(true))
            }
            Runtime::StoreReference => {
                let name = text(a, arg(1))?;
                self.store_reference(a, arg(0), &name, arg(2), arg(3) == Value::Bool(true))?;
                Ok(Value::Undefined)
            }
            Runtime::ThrowConstAssignError => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            Runtime::DefineClass => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a constant pool index")]
                let k = arg(0).as_number().map_or(usize::MAX, |k| k as usize);
                let Some(Constant::Class(b)) = loaded.bytecode().constants.get(k) else { unreachable!("a class boilerplate") };
                Self::define_class(a, b, args)
            }
            Runtime::SetFunctionName => {
                if let Some(f) = arg(0).as_object() {
                    a.set_function_name(f, arg(1), None)?;
                }
                Ok(Value::Undefined)
            }
            Runtime::CreateAutoAccessor => {
                let name = text(a, arg(2))?;
                Ok(a.auto_accessor(arg(0), arg(1) == Value::Bool(true), &name).into())
            }
            Runtime::CreatePrivateNameSymbol | Runtime::CreatePrivateBrandSymbol => {
                let desc = text(a, arg(0))?;
                Ok(Value::Symbol(a.private_name(&desc)))
            }
            // The array is for the class alone, whose code takes one of these out.
            Runtime::CreatePrivateAccessors => Ok(a.array_from_slice(&[arg(0), arg(1)]).into()),
            Runtime::LoadFromSuper | Runtime::LoadKeyedFromSuper => {
                let base = a.super_proto(arg(1))?;
                a.super_get(base, arg(2), arg(0))
            }
            Runtime::LoadFromSuperBase => a.super_get(arg(1).as_object(), arg(2), arg(0)),
            Runtime::SuperBase => Ok(a.super_proto(arg(0))?.map_or(Value::Null, Value::Object)),
            Runtime::StoreToSuper | Runtime::StoreKeyedToSuper => {
                a.super_set(arg(1).as_object(), arg(2), arg(3), arg(0), arg(4) == Value::Bool(true))?;
                Ok(arg(3))
            }
            Runtime::ThrowUnsupportedSuperError => Err(a.throw(ErrorKind::Reference, "Unsupported reference to 'super'")),
            Runtime::ThrowStaticPrototypeError => Err(a.throw(ErrorKind::Type, "Classes may not have a static property named 'prototype'")),
            Runtime::ThrowReferenceError => {
                let m = text(a, arg(0))?;
                Err(a.throw(ErrorKind::Reference, &m))
            }
            Runtime::ThrowTypeError => {
                let m = text(a, arg(0))?;
                Err(a.throw(ErrorKind::Type, &m))
            }
            Runtime::InitializeDisposableStack => {
                let kind = ObjectKind::DisposableStack(Box::default());
                Ok(ObjectData { kind, ..ObjectData::default() }.alloc(a.mc).into())
            }
            Runtime::AddDisposableValue | Runtime::AddAsyncDisposableValue => {
                if let Some(resource) = a.resource_of(arg(1), rt == Runtime::AddAsyncDisposableValue)?
                    && let Some(stack) = arg(0).as_object()
                {
                    a.add_resource(stack, resource);
                }
                Ok(arg(1))
            }
            Runtime::SuppressInDisposableStack | Runtime::DisposeDisposableStack | Runtime::FinishDisposableStack => {
                let Some(stack) = arg(0).as_object() else { return Ok(Value::Undefined) };
                match rt {
                    Runtime::SuppressInDisposableStack => a.suppress(stack, arg(1)),
                    Runtime::DisposeDisposableStack => return Ok(a.dispose_resources(stack)?.unwrap_or_default()),
                    _ => a.disposed(stack)?,
                }
                Ok(Value::Undefined)
            }
            Runtime::ThrowSymbolAsyncIteratorInvalid => Err(a.throw(ErrorKind::Type, "Result of the Symbol.asyncIterator method is not an object")),
            Runtime::ThrowThrowMethodMissing => Err(a.throw(ErrorKind::Type, "The iterator does not provide a 'throw' method")),
            Runtime::ThrowIteratorResultNotAnObject => {
                let what = a.describe(arg(0));
                Err(a.throw(ErrorKind::Type, &alloc::format!("Iterator result {what} is not an object")))
            }
            Runtime::ThrowPatternAssignmentNonCoercible => {
                let what = a.describe(arg(0));
                Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot destructure '{what}' as it is undefined or null.")))
            }
            Runtime::ResolvePossiblyDirectEval => {
                let (callee, source) = (arg(0), arg(1));
                let real = matches!(callee.kind(), ValueKind::Object(o) if ScopeLocal::ptr_eq(o, a.context.eval));
                if !real {
                    return Ok(callee);
                }
                let s = match source.kind() {
                    ValueKind::String(s) => s,
                    ValueKind::Object(o) => match a.platform.code_for_eval(a, o)? {
                        Some(s) => s,
                        None => return Ok(callee),
                    },
                    _ => return Ok(callee),
                };
                let (caller, strict) = j8compiler::EvalCaller::decode(arg(3).as_number());
                let src = s.source_text();
                a.platform.allow_code(a, &src, j8framework::CodeSource::Eval { direct: true, value: source })?;
                let parameters = match arg(4).as_number().filter(|index| *index >= 1.0) {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the compiler emits a positive one-based index")]
                    Some(index) => match loaded.bytecode().constants.get(index as usize - 1) {
                        Some(Constant::Scope(scope)) => &scope.variables[..],
                        _ => &[],
                    },
                    None => &[],
                };
                let module = match j8compiler::compile_direct_unit(&j8framework::Source { text: &src, file: EVAL_FILE }, strict, s.lone_surrogates(), self.debug_info(), parameters, caller) {
                    Ok(m) => m,
                    Err(e) => return Err(a.raise(e)),
                };
                let main = self.load(a.mc, module, "", ScriptText::from(&*src));
                self.remember_origin(main);
                let closure = Closure::new(main, arg(6).as_context());
                Ok(self.function_object(a, closure).into())
            }
            Runtime::DynamicImportCall => {
                let phase = match arg(2).as_number() {
                    Some(0.0) => j8framework::ImportPhase::Source,
                    Some(1.0) => j8framework::ImportPhase::Defer,
                    _ => j8framework::ImportPhase::Evaluation,
                };
                if let Some(hook) = self.module_hooks.get().import {
                    return hook(a, self.origin(loaded.base), arg(1), arg(3), phase);
                }
                let referrer = self.referrer(self.origin(loaded.base));
                self.dynamic_import(a, &referrer, arg(1), arg(3), phase)
            }
            Runtime::DefineAccessorPropertyUnchecked => {
                if let Some(o) = arg(0).as_object() {
                    let named = arg(4).as_number() == Some(1.0);
                    if let Some(g) = arg(2).as_object() {
                        if named {
                            a.set_function_name(g, arg(1), Some("get"))?;
                        }
                        a.define_accessor_keyed(o, arg(1), g, false, true)?;
                    }
                    if let Some(s) = arg(3).as_object() {
                        if named {
                            a.set_function_name(s, arg(1), Some("set"))?;
                        }
                        a.define_accessor_keyed(o, arg(1), s, true, true)?;
                    }
                }
                Ok(Value::Undefined)
            }
            Runtime::InternalSetPrototype => {
                if let Some(o) = arg(0).as_object() {
                    match arg(1).kind() {
                        ValueKind::Object(p) => o.set_proto(a.mc, Some(p)),
                        ValueKind::Null => o.set_proto(a.mc, None),
                        _ => {}
                    }
                }
                Ok(arg(0))
            }
            other => Err(a.throw(ErrorKind::Syntax, &alloc::format!("runtime function {other:?} is not supported yet"))),
        }
    }

    /// An execution with no frame yet.
    fn state<'scope>(&self, a: &mut Scope<'scope, '_>) -> State<'scope> {
        let frames = self.spare_frames.borrow_mut().pop().unwrap_or_else(|| Vec::with_capacity(FRAMES_RESERVED));
        let mut regs = a.take_regs();
        regs.clear();
        State { regs, side: a.take_regs(), frames, ..State::default() }
    }

    /// An execution of `closure`, called (or resumed) with `this` and `args`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    fn state_for<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        loaded: &Loaded,
        closure: Closure<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        how: Opening<'scope>,
    ) -> State<'scope> {
        let mut st = self.state(a);
        if let Args::Values(args) = args {
            st.regs.extend([callee, this]);
            st.regs.extend_from_slice(args);
            if self.open_in_place(a, &mut st, loaded, closure.func, callee, this, args.len(), how, 0, NO_RESULT) {
                return st;
            }
            st.regs.clear();
        }
        let f = self.open(a, &mut st, loaded, closure, callee, this, args, how, 0, NO_RESULT);
        st.frames.push(f);
        st
    }

    /// The intrinsic a `Runtime::Inline…` function runs.
    fn inline(rt: Runtime) -> Option<Intrinsic> {
        use Intrinsic as I;
        use Runtime as R;
        Some(match rt {
            R::InlineCopyDataProperties => I::CopyDataProperties,
            R::InlineCopyDataPropertiesWithExcludedPropertiesOnStack => I::CopyDataPropertiesWithExcludedPropertiesOnStack,
            R::InlineCreateJSGeneratorObject => I::CreateJSGeneratorObject,
            R::InlineAsyncFunctionEnter => I::AsyncFunctionEnter,
            R::InlineAsyncFunctionAwait => I::AsyncFunctionAwait,
            R::InlineAsyncFunctionResolve => I::AsyncFunctionResolve,
            R::InlineAsyncFunctionReject => I::AsyncFunctionReject,
            R::InlineCreateAsyncFromSyncIterator => I::CreateAsyncFromSyncIterator,
            R::InlineGeneratorGetResumeMode => I::GeneratorGetResumeMode,
            R::InlineAsyncGeneratorAwait => I::AsyncGeneratorAwait,
            R::InlineAsyncGeneratorYieldWithAwait => I::AsyncGeneratorYieldWithAwait,
            R::InlineAsyncGeneratorResolve => I::AsyncGeneratorResolve,
            R::InlineAsyncGeneratorReject => I::AsyncGeneratorReject,
            R::InlineGeneratorYieldResult => I::GeneratorYieldResult,
            R::InlineGeneratorClose => I::GeneratorClose,
            R::InlineGetImportMetaObject => I::GetImportMetaObject,
            _ => return None,
        })
    }

    /// An execution without frames, which [`Self::keep_state`] takes back.
    fn spare_state<'scope>(&self) -> Box<State<'scope>> {
        let Some(spare) = self.spare_states.borrow_mut().pop() else {
            return Box::new(State { frames: Vec::with_capacity(FRAMES_RESERVED), ..State::default() });
        };
        // SAFETY: there is nothing in it.
        unsafe { core::mem::transmute::<Box<State<'static>>, Box<State<'scope>>>(spare) }
    }

    fn keep_state(&self, mut st: Box<State<'_>>) {
        st.regs.clear();
        st.side.clear();
        st.frames.clear();
        st.message = Value::default();
        let mut spare = self.spare_states.borrow_mut();
        if spare.len() < SPARE_STATES && st.regs.capacity() <= SPARE_STATE_REGS {
            // SAFETY: nothing of its scope is left in it.
            spare.push(unsafe { core::mem::transmute::<Box<State<'_>>, Box<State<'static>>>(st) });
        }
    }

    fn recycle<'scope>(&self, a: &mut Scope<'scope, '_>, st: State<'scope>) {
        let State { regs, side, mut frames, .. } = st;
        a.give_regs(side);
        a.give_regs(regs);
        frames.clear();
        let mut spare = self.spare_frames.borrow_mut();
        if spare.len() < SPARE_FRAMES {
            spare.push(frames);
        }
    }

    /// How a generator was resumed last.
    fn resume_mode<'scope>(co: JsObject<'scope>) -> Value<'scope> {
        Value::Number(Self::coroutine(co, |c| if matches!(c.waiting, j8framework::Waiting::Rethrow) { RESUME_RETHROW } else { f64::from(c.mode) }))
    }

    /// What generator `g` gives for its value `v`: a result object, or `v` itself if whoever resumed it said so.
    fn yield_result<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>, g: Value<'scope>) -> Value<'scope> {
        let plain = g.as_object().is_some_and(|co| {
            Self::coroutine_mut(a, co, |c| {
                let asked = c.plainly == j8framework::Plainly::Asked;
                if asked {
                    c.plainly = j8framework::Plainly::Given;
                }
                asked
            })
        });
        if plain { v } else { a.iter_result(v, false).into() }
    }

    /// An execution of a generator's function that ran before, from where it was.
    fn open_again<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, loaded: &Loaded, func: FuncId) -> Option<State<'scope>> {
        let prepared = loaded.prepared.get()?;
        let at = Self::coroutine(co, |c| c.frame.continuation) as usize;
        let resume = loaded.bytecode().insns.get(at).filter(|w| w.op() == Some(Op::ResumeGenerator) && self.tier.is_none())?;
        a.profiler.enter(func);
        if !prepared.heat.is_made() {
            self.warm(loaded, prepared);
        }
        let mut st = self.state(a);
        let top = usize::from(prepared.registers).max(2 + usize::from(prepared.params));
        st.regs.reserve(top);
        st.side.extend_from_slice(&[co.into(), Value::Uninit]);
        let argc = Self::coroutine(co, |c| {
            let args = c.frame.params.get(1..).unwrap_or_default();
            if prepared.keeps_args {
                st.side.extend_from_slice(args);
            }
            // What the function would do first: find where it was, and take back its registers.
            st.regs.extend_from_slice(&c.frame.regs);
            st.regs.resize(top, Value::Undefined);
            st.regs[usize::from(resume.d())] = c.input;
            args.len()
        });
        st.frames.push(Frame { func, loaded: LoadedRef::from(loaded), pc: at + 1, insn: 0, base: 0, registers: top, ret: NO_RESULT, side: 0, argc, note: Frame::SLOW, construct: false });
        Some(st)
    }

    fn resume_open<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Resumed<'scope>, Error> {
        use j8framework::{CoroutineState as S, Settlement, Waiting as W};
        let level = self.deeper(a)?;
        a.check_stack()?;
        let mut mode = mode;
        let (state, step, callee) = Self::coroutine_mut(a, co, |c| {
            let (state, callee) = (c.state, c.frame.closure);
            let mut rethrow = false;
            match core::mem::replace(&mut c.waiting, W::Nothing) {
                W::Yield(_) if mode == Resume::Next => return (state, Some(Step::Yield(value)), callee),
                W::Yield(_) => rethrow = true,
                W::Return => mode = if mode == Resume::Next { Resume::Return } else { Resume::Throw },
                W::Nothing | W::Await(_) | W::Rethrow => {
                    if c.requests.is_some() && mode == Resume::Return && state != S::Running {
                        c.waiting = W::Return;
                        return (state, Some(Step::Await(value)), callee);
                    }
                }
            }
            if state == S::Suspended {
                c.state = S::Running;
                c.mode = mode;
                c.input = value;
                c.settlement = Settlement::Nothing;
                if rethrow {
                    c.waiting = W::Rethrow;
                }
            }
            (state, None, callee)
        });
        if let Some(step) = step {
            return Ok(Resumed::Step(step));
        }
        match (state, mode) {
            (S::Suspended, _) => {}
            (S::Running, _) => return Err(a.throw(ErrorKind::Type, "Generator is already running")),
            (S::Completed, Resume::Next) => return Ok(Resumed::Step(Step::Done(Value::Undefined))),
            (S::Completed, Resume::Return) => return Ok(Resumed::Step(Step::Done(value))),
            (S::Completed, Resume::Throw) => return Err(a.throw_value(value)),
        }
        let Some(closure) = callee.as_object().and_then(|o| o.closure()) else { unreachable!("a generator's function") };
        if let Some(st) = self.open_again(a, co, self.function(closure.func), closure.func) {
            return Ok(Resumed::Frame(st, level));
        }
        let params = Self::coroutine(co, |c| c.frame.params.clone());
        let (this, args) = params.split_first().map_or((Value::Undefined, &[][..]), |(t, rest)| (*t, rest));
        let st = self.state_for(a, self.function(closure.func), closure, callee, this, Args::Values(args), Opening::Resume(co));
        Ok(Resumed::Frame(st, level))
    }

    #[inline(never)]
    fn resume_held<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error> {
        match self.resume_open(a, co, mode, value)? {
            Resumed::Step(step) => Ok(step),
            Resumed::Frame(st, level) => {
                let mut held = [Value::Object(co)];
                let (r, _) = a.holding(&mut held, |a| {
                    a.gc_safe.set(false);
                    self.safe_next.set(true);
                    self.run_frame(a, st, level)
                });
                let Some(co) = held[0].as_object() else { unreachable!("a coroutine") };
                self.resume_close(a, co, r)
            }
        }
    }

    fn resume_close<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, r: Result<Value<'scope>, Error>) -> Result<Step<'scope>, Error> {
        use j8framework::{CoroutineState as S, Settlement, Waiting as W};
        let v = match r {
            Ok(v) => v,
            Err(e) => {
                Self::coroutine_mut(a, co, |c| c.state = S::Completed);
                a.done_waiting(co);
                return Err(e);
            }
        };
        let (suspended, waiting, settlement) = Self::coroutine_mut(a, co, |c| {
            let suspended = c.state == S::Suspended;
            if !suspended {
                c.state = S::Completed;
            }
            (suspended, c.waiting, core::mem::replace(&mut c.settlement, Settlement::Nothing))
        });
        if !suspended {
            a.done_waiting(co);
        }
        match (suspended, waiting, settlement) {
            (true, W::Await(w) | W::Yield(w), _) => Ok(Step::Await(w)),
            (true, _, Settlement::Resolved(x)) => Ok(Step::Yield(x)),
            (true, ..) => Ok(Step::Yield(v)),
            (false, _, Settlement::Rejected(e)) => Err(a.throw_value(e)),
            (false, _, Settlement::Resolved(x)) => Ok(Step::Done(x)),
            (false, ..) => Ok(Step::Done(v)),
        }
    }

    fn frames<'s, 'scope: 's>(&'s self) -> impl Iterator<Item = (&'s State<'scope>, &'s Frame)> + 's {
        let mut at = self.active.0.get();
        let states = core::iter::from_fn(move || {
            let running = unsafe { at?.as_ref() };
            at = running.outer;
            Some(unsafe { running.state.cast::<State<'scope>>().as_ref() })
        });
        // SAFETY: a frame's code lives as long as the frame.
        states.flat_map(|st| st.frames.iter().rev().map(move |f| (st, f))).filter(|(_, f)| !unsafe { f.loaded.get() }.twin.get())
    }

    fn run_frame<'scope>(&self, a: &mut Scope<'scope, '_>, st: State<'scope>, level: usize) -> Result<Value<'scope>, Error> {
        self.deep(level, || self.execute(a, st, &mut None).map(Outcome::returned))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mutability {
    Mutable,
    Const,
    FunctionName,
}

impl From<&ContextName> for Mutability {
    fn from(n: &ContextName) -> Self {
        match (n.function_name, n.constant) {
            (true, _) => Mutability::FunctionName,
            (false, true) => Mutability::Const,
            (false, false) => Mutability::Mutable,
        }
    }
}

enum Found<'scope> {
    Slot(JsEnv<'scope>, usize, Mutability),
    Import(j8framework::ResolvedBinding<'scope>),
    Object(JsObject<'scope>),
    With(JsObject<'scope>),
    Nothing,
}

/// Names an executor to `Invoke::find`.
struct ExecutorBrand;

impl<'scope> Invoke<'scope> for Executor<'_> {
    fn serve_interrupts(&self, agent: &mut Scope<'scope, '_>) {
        Self::serve_interrupts(self, agent);
    }

    fn spend(&self, a: &Scope<'scope, '_>, units: usize) {
        self.owe_nested(a, units);
    }

    fn find(&self, brand: TypeId) -> Option<NonNull<()>> {
        (brand == TypeId::of::<ExecutorBrand>()).then(|| NonNull::from(self).cast())
    }

    fn call(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(o) = callee.as_object().filter(|&o| a.is_elsewhere(o)) {
            return a.at_home_of(o, |a| self.call(a, callee, this, args));
        }
        let safe = a.gc_safe.replace(false);
        let level = self.deeper(a)?;
        a.check_stack()?;
        let direct = callee.as_object().and_then(|o| o.closure()).filter(|c| !self.code(c).class_constructor);
        let resolved;
        let (closure, callee, this, args) = match direct {
            Some(c) => (c, callee, this, Args::Values(args)),
            None => {
                // A native callee runs inside `resolve`. Its Rust caller keeps values across a plain call, so the
                // native is a raw frame unless the call is a safe one: a safe call the native makes (Array iteration,
                // an embedder's eval_code_safe) then waits, as it does beneath an execute entered with a plain call.
                let raw = (!safe).then(|| self.raw_frame(a.stop));
                let r = self.resolve(a, &[], callee, this, Args::Values(args), level);
                drop(raw);
                resolved = r?;
                match &resolved {
                    Callee::Done(v) => return Ok(*v),
                    Callee::Closure { closure, callee, this, args } => (*closure, *callee, *this, args.args()),
                }
            }
        };
        let loaded = self.code(&closure);
        let mut st = self.spare_state();
        let opened = match args {
            Args::Values(args) => {
                st.regs.extend([callee, this]);
                st.regs.extend(args.iter().copied());
                self.open_in_place(a, &mut st, loaded, closure.func, callee, this, args.len(), Opening::Call, 0, NO_RESULT)
            }
            Args::Regs { .. } => false,
        };
        if !opened {
            st.regs.clear();
            let f = self.open(a, &mut st, loaded, closure, callee, this, args, Opening::Call, 0, NO_RESULT);
            st.frames.push(f);
        }
        self.safe_next.set(safe);
        let r = self.deep(level, || self.execute_in(a, &mut st, &mut None));
        self.keep_state(st);
        r.map(|v| v.expect("only the outermost execution pauses"))
    }

    fn callback(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> j8framework::Callback<'scope> {
        self.prepare_callback(a, callee, this)
    }

    fn capture(&self, _: &Scope<'scope, '_>, limit: usize) -> Vec<j8framework::Captured> {
        let captured = |(_, f): (&State<'_>, &Frame)| j8framework::Captured { code: f.loaded.0, at: u32::try_from(f.insn).unwrap_or(u32::MAX), constructor: f.construct };
        self.frames().take(limit).map(captured).collect()
    }

    fn call_site(&self, _: &Scope<'scope, '_>, frame: &j8framework::Captured) -> j8framework::CallSite {
        // Errors of a quick function are thrown away: the interpreter runs it again.
        debug_assert_ne!(frame.at as usize, Frame::NOWHERE, "machine code did not say where it is");
        let loaded: &Loaded = unsafe { frame.code.get() };
        let (line, column) = self.bytecode_of(loaded).position_at(frame.at).zip(loaded.script()).map_or((0, 0), |(p, s)| s.locate(p.source));
        j8framework::CallSite { function: loaded.info.name.as_str().into(), script: self.referrer(loaded.base).into(), line, column, constructor: frame.constructor }
    }

    fn collect(&self, a: &mut Scope<'scope, '_>, held: &mut [Value<'scope>]) -> bool {
        self.collect_in_native(a, held)
    }

    fn source_text(&self, closure: &Closure<'scope>) -> Option<alloc::string::String> {
        let loaded = self.code(closure);
        loaded.script()?.part(loaded.source.clone()).map(Into::into)
    }

    fn constructs(&self, closure: &Closure<'scope>) -> bool {
        let loaded: &Loaded = unsafe { closure.code.expect("closures carry their code").get() };
        loaded.constructs || loaded.class_constructor
    }

    fn told_of(&self, a: &mut Scope<'scope, '_>, function: JsObject<'scope>) -> Option<Value<'scope>> {
        let plain = |c: Closure<'scope>| {
            let loaded = self.code(&c);
            loaded.constructs && !loaded.class_constructor && !loaded.strict
        };
        let tells = |a: &Scope<'scope, '_>, o: JsObject<'scope>| !a.is_elsewhere(o) && o.closure().is_some_and(plain);
        if !tells(a, function) {
            return None;
        }
        // The first register has the function until that is overwritten.
        let of = |st: &State<'scope>, f: &Frame| st.regs.get(f.base).and_then(|v| v.as_object()).filter(|o| o.closure().and_then(|c| c.code).is_some_and(|code| code.id() == f.loaded.0.id()));
        // The thrower is the getter of both names, so the instruction that asks has to say which it is.
        let mut frames = self.frames().peekable();
        let which = |name: &str| ["caller", "arguments"].into_iter().find(|&n| n == name);
        let asked = frames.peek().and_then(|(st, f)| {
            let loaded: &Loaded = unsafe { f.loaded.0.get() };
            let w = self.bytecode_of(loaded).insns.get(f.insn).copied()?;
            match w.op()? {
                Op::GetNamed => which(Self::name_at(loaded, usize::from(w.b()))),
                Op::CallNamed => which(Self::name_at(loaded, usize::from(w.d()))),
                // Also what functions with very many constants do for a name.
                Op::GetKeyed => match st.regs.get(f.base + usize::from(w.b()))?.kind() {
                    ValueKind::String(name) => which(&name.to_string()),
                    _ => None,
                },
                _ => None,
            }
        });
        let Some(asked) = asked else { return Some(Value::Null) };
        let Some((st, f)) = frames.find(|&(st, f)| of(st, f).is_some_and(|o| ScopeLocal::ptr_eq(o, function))) else { return Some(Value::Null) };
        if asked == "arguments" {
            let loaded: &Loaded = unsafe { f.loaded.0.get() };
            if !loaded.prepared().keeps_args {
                return Some(Value::Null);
            }
            let args = f.args(&st.side);
            drop(frames);
            return Some(a.arguments_object(None, &args, Some(function.into())).into());
        }
        // Native functions between them start another state. The code of an `eval` is as if it were in the function.
        let is_main = |f: &Frame| {
            let loaded: &Loaded = unsafe { f.loaded.0.get() };
            loaded.id.0 == loaded.base
        };
        let caller = frames.take_while(|(outer, _)| core::ptr::eq(*outer, st)).find(|(_, f)| !is_main(f)).and_then(|(st, f)| of(st, f));
        Some(caller.filter(|&o| tells(a, o)).map_or(Value::Null, Value::Object))
    }

    fn subtracts(&self, a: &Scope<'scope, '_>, callee: Value<'scope>) -> Option<bool> {
        /// The registers of the parameters.
        const PARAMETERS: [u16; 2] = [2, 3];
        let loaded = self.code(&callee.as_object()?.closure()?);
        if self.debug.is_some() || a.profiler.is_enabled() || loaded.generator || loaded.asynchronous || loaded.class_constructor || loaded.body.get().is_none() {
            return None;
        }
        let code = self.bytecode_of(loaded);
        let &[subtract, back] = &code.insns[..] else { return None };
        if code.params != 2 || subtract.op() != Some(Op::Sub) || back.op() != Some(Op::Return) || back.a() != subtract.d() {
            return None;
        }
        let of = [subtract.a(), subtract.b()];
        if of == PARAMETERS { Some(false) } else { (of == [PARAMETERS[1], PARAMETERS[0]]).then_some(true) }
    }

    fn ignores_after(&self, a: &Scope<'scope, '_>, callee: Value<'scope>, count: u16) -> bool {
        let Some((o, closure)) = callee.as_object().and_then(|o| Some((o, o.closure()?))) else { return false };
        let loaded = self.code(&closure);
        if a.is_elsewhere(o) || self.debug.is_some() || loaded.generator || loaded.asynchronous || loaded.class_constructor {
            return false;
        }
        if loaded.body.get().is_none() {
            self.compile_deferred(a.mc, loaded);
        }
        u32::from(self.bytecode_of(loaded).params) <= u32::from(count) && !loaded.prepared().keeps_args
    }

    fn require_module(&self, a: &mut Scope<'scope, '_>, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        self.require_module(a, path, text)
    }

    fn eval_code(&self, a: &mut Scope<'scope, '_>, src: &str, kind: j8framework::CodeKind, hidden: bool) -> Result<Value<'scope>, Error> {
        let safe = a.gc_safe.replace(false);
        let main = match self.known_eval(a, src, kind, hidden) {
            Some(main) => main,
            None => {
                let file = Executor::source_url(src).unwrap_or(EVAL_FILE);
                let module = match CodeUnit::compile_eval(&j8framework::Source { text: src, file }, kind, hidden, self.debug_info()) {
                    Ok(m) => m,
                    Err(e) => return Err(e),
                };
                let main = self.load_script(a.mc, module, file, src.into());
                self.remember_origin(main);
                self.keep_eval(a, src, kind, hidden, main);
                main
            }
        };
        let level = self.deeper(a)?;
        self.deep(level, || self.run_script_from(a, main, safe))
    }

    fn import(&self, a: &mut Scope<'scope, '_>, specifier: Value<'scope>) -> Result<Value<'scope>, Error> {
        // The script may be one of another realm: where it is from is all that counts here.
        let referrer = self.running_script().map(|base| self.referrer(self.origin(base))).unwrap_or_default();
        self.dynamic_import(a, &referrer, specifier, Value::Undefined, j8framework::ImportPhase::Evaluation)
    }

    fn resume(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error> {
        let function = Self::coroutine(co, |c| c.frame.closure).as_object();
        if let Some(function) = function.filter(|&f| a.is_elsewhere(f)) {
            return a.at_home_of(function, |a| a.resume(co, mode, value));
        }
        if a.gc_safe.replace(false) {
            return self.resume_held(a, co, mode, value);
        }
        match self.resume_open(a, co, mode, value)? {
            Resumed::Step(step) => Ok(step),
            Resumed::Frame(st, level) => {
                let r = self.run_frame(a, st, level);
                self.resume_close(a, co, r)
            }
        }
    }

    fn construct(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        if let Some(o) = callee.as_object().filter(|&o| a.is_elsewhere(o)) {
            self.refused.set(None);
            let made = a.at_home_of(o, |a| self.construct_here(a, callee, args, new_target));
            // That the constructor did not make an object is found once it has ended, so not in its realm.
            return match (made, self.refused.take()) {
                (Err(_), Some(message)) => Err(a.throw(message.0, message.1)),
                (made, _) => made,
            };
        }
        let made = self.construct_here(a, callee, args, new_target);
        self.refused.set(None);
        made
    }
}

impl Executor<'_> {
    /// Notes that the construction that started the execution fails because of what the constructor returned.
    fn refuse<'scope>(&self, a: &Scope<'scope, '_>, st: &State<'scope>, kind: ErrorKind, message: &'static str) -> Error {
        if st.frames.len() == 1 && st.f().construct {
            self.refused.set(Some((kind, message)));
        }
        a.throw(kind, message)
    }

    fn construct_here<'scope>(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let level = self.deeper(a)?;
        a.check_stack()?;
        let mut st = self.state(a);
        // As in `call`: a native constructor runs inside `prepare`, beneath a Rust caller that keeps values.
        let raw = self.raw_frame(a.stop);
        let prepared = self.prepare(a, &mut st, callee, args.to_vec(), new_target, level, 0, NO_RESULT, false);
        drop(raw);
        match prepared {
            Ok(Prepared::Frame(f)) => {
                st.frames.push(f);
                self.run_frame(a, st, level)
            }
            r => {
                self.recycle(a, st);
                match r? {
                    Prepared::Done(v) => Ok(v),
                    Prepared::Frame(_) => unreachable!("handled above"),
                }
            }
        }
    }
}

#[derive(Collect)]
#[collect(no_drop)]
enum After<'scope> {
    /// The value is the job's.
    Value,
    Entry,
    /// A body of `Job::evaluation`.
    Module,
    Reaction(Option<j8framework::Capability<'scope>>),
    Await(JsObject<'scope>),
}

#[derive(Clone, Copy)]
enum Held {
    Value,
    Entry,
    Module,
    Reaction(bool),
    Await,
}

impl<'scope> After<'scope> {
    fn hold(self, a: &mut Scope<'scope, '_>) -> Held {
        match self {
            After::Value => Held::Value,
            After::Module => Held::Module,
            After::Entry => Held::Entry,
            After::Reaction(None) => Held::Reaction(false),
            After::Reaction(Some(c)) => {
                a.handles.extend([c.promise, c.resolve, c.reject]);
                Held::Reaction(true)
            }
            After::Await(co) => {
                a.handles.push(co.into());
                Held::Await
            }
        }
    }
}

impl Held {
    fn restore<'scope>(self, a: &mut Scope<'scope, '_>, mark: usize) -> After<'scope> {
        let held = a.handles.split_off(mark);
        match (self, held.as_slice()) {
            (Held::Reaction(true), &[promise, resolve, reject]) => After::Reaction(Some(j8framework::Capability { promise, resolve, reject })),
            (Held::Await, &[co]) => After::Await(co.as_object().expect("a held coroutine")),
            (Held::Reaction(false), &[]) => After::Reaction(None),
            (Held::Value, &[]) => After::Value,
            (Held::Module, &[]) => After::Module,
            (Held::Entry, &[]) => After::Entry,
            _ => unreachable!("the held values match what was held"),
        }
    }
}

#[derive(Collect)]
#[collect(no_drop)]
struct Execution<'scope> {
    state: State<'scope>,
    after: After<'scope>,
}

j8framework::paragc::brand!(
    ParkedBrand = for<'heap, 'scope> j8framework::GcCell<'scope, Option<Execution<'scope>>>
);

type Parked<'p> = j8framework::ScopeGlobal<'p, ParkedBrand>;

type Root<'p> = j8framework::ScopeGlobal<'p, j8framework::ValueBrand>;

enum Work<'p> {
    Script {
        module: CodeUnit,
        file: alloc::string::String,
        text: ScriptText,
    },
    Module {
        text: alloc::string::String,
        file: alloc::string::String,
    },
    Entry {
        text: alloc::string::String,
        file: alloc::string::String,
    },
    /// Calls the default export of an entry module once it is evaluated.
    Default {
        module: u32,
        file: alloc::string::String,
    },
    Call {
        callee: Root<'p>,
        args: Vec<Root<'p>>,
    },
    Settle {
        settle: j8framework::Settle,
        resolve: Root<'p>,
        reject: Option<Root<'p>>,
    },
    Drain,
    Spent,
}

enum Next<'scope> {
    Run(Execution<'scope>),
    Paused,
    Done,
}

/// One entry into JavaScript: a script, a module, a call or the settling of a promise. However it starts, it runs the same way: in slices, until its
/// code and every microtask have run.
pub struct Job<'p> {
    work: Work<'p>,
    parked: Option<Parked<'p>>,
    evaluation: Option<j8framework::Evaluating>,
    value: Option<Root<'p>>,
    entry: Option<Root<'p>>,
    /// What the code threw: the job fails with it once its microtasks have run.
    thrown: Option<Root<'p>>,
}

impl<'p> From<Work<'p>> for Job<'p> {
    fn from(work: Work<'p>) -> Self {
        Self { work, parked: None, evaluation: None, value: None, entry: None, thrown: None }
    }
}

impl<'p> Job<'p> {
    pub(crate) fn call(callee: Root<'p>, args: Vec<Root<'p>>) -> Self {
        Self::from(Work::Call { callee, args })
    }

    pub(crate) fn settle(settle: j8framework::Settle, resolve: Root<'p>, reject: Option<Root<'p>>) -> Self {
        Self::from(Work::Settle { settle, resolve, reject })
    }
}

impl<'p> Executor<'p> {
    pub const SLICE: usize = 100_000;

    pub fn start(&self, src: &j8framework::Source<'_>, kind: j8framework::ScriptKind) -> Result<Job<'p>, Error> {
        let script = |cache: Option<&CodeCache>| {
            // The functions left for their first call hold on to the text too, so it is copied once.
            let text = ScriptText::from(src.text);
            let module = match cache {
                Some(cache) => cache.script(src, self.debug_info())?,
                None => CodeUnit::compile_lazily(&text, src.file, self.debug_info())?,
            };
            Ok::<_, Error>(Work::Script { module, file: src.file.into(), text })
        };
        Ok(Job::from(match kind {
            j8framework::ScriptKind::Classic => script(None)?,
            j8framework::ScriptKind::Shared => script(self.cache.as_deref())?,
            j8framework::ScriptKind::Module => Work::Module { text: src.text.into(), file: src.file.into() },
            j8framework::ScriptKind::Entry => Work::Entry { text: src.text.into(), file: src.file.into() },
        }))
    }

    pub fn checkpoint() -> Job<'p> {
        Job::from(Work::Drain)
    }

    pub fn resume(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        job: &mut Job<'p>,
        quota: &mut j8framework::Quota,
    ) -> Result<Option<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>>, Error> {
        let mut budget = Some(quota.left());
        let done = isolate.enter(cx, self, |a| self.advance(a, job, &mut budget));
        let (used, owed) = (quota.left() - budget.unwrap_or(0), self.owed.take());
        if let Some(m) = &self.meter {
            m.pay(used.saturating_add(owed));
        }
        quota.spend(used);
        quota.charge(owed);
        if done? {
            return Ok(job.value.take());
        }
        quota.spend(quota.left());
        Ok(None)
    }

    fn advance<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<bool, Error> {
        loop {
            match self.step(a, job, budget) {
                Ok(None) => {}
                Ok(Some(done)) => return Ok(done),
                // Its microtasks run all the same
                Err(Error::Exception) if !matches!(job.work, Work::Spent) => {
                    let thrown = a.take_exception();
                    if job.thrown.is_none() {
                        job.thrown = Some(a.global(thrown));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Runs one piece of `job`: Some(false) when the budget is spent, Some(true) when the job is over.
    fn step<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<Option<bool>, Error> {
        let running = match job.parked.take() {
            Some(root) => j8framework::CellExt::borrow_mut(a.mc.fetch(&root), a.mc).take().expect("a parked execution"),
            None => match self.next_running(a, job, budget)? {
                Next::Run(r) => r,
                Next::Paused => return Ok(Some(false)),
                Next::Done => return Self::conclude(a, job).map(|()| Some(true)),
            },
        };
        let Execution { state, after } = running;
        let mark = a.handles.len();
        let held = after.hold(a);
        let r = self.execute(a, state, budget);
        let after = held.restore(a, mark);
        let r = match r {
            Ok(Outcome::Paused(state)) => {
                job.parked = Some(a.mc.stash::<ParkedBrand>(a.mc.alloc(j8framework::GcCell::new(a.mc, Some(Execution { state: *state, after })))));
                return Ok(Some(false));
            }
            Ok(Outcome::Return(v)) => Ok(v),
            Err(e) => Err(e),
        };
        self.finished(a, job, after, r).map(|()| None)
    }

    /// The result of `job`, whose code and microtasks have all run.
    fn conclude(a: &mut Scope<'_, '_>, job: &mut Job<'p>) -> Result<(), Error> {
        if let Some(thrown) = job.thrown.take() {
            let thrown = a.local(&thrown);
            return Err(a.rethrow(thrown));
        }
        if let Some(entry) = job.entry.take() {
            let promise = a.local(&entry);
            match Scope::promise_state(promise) {
                Some(j8framework::Settled::Rejected(reason)) => return Err(a.throw_value(reason)),
                Some(j8framework::Settled::Pending) => {
                    if let Some(p) = promise.as_object() {
                        a.set_promise_handled(p, false);
                    }
                }
                _ => {}
            }
            job.value = Some(entry);
        }
        if job.value.is_none() {
            job.value = Some(a.global(Value::Undefined));
        }
        Ok(())
    }

    /// Calls `callee` as a piece of `job`: as an execution of its own when it is a function of the program's, at once when it is a native.
    fn calling<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, callee: Value<'scope>, args: &[Value<'scope>], after: After<'scope>) -> Result<Option<Next<'scope>>, Error> {
        if let Some(state) = self.opened(a, callee, args) {
            return Ok(Some(Next::Run(Execution { state, after })));
        }
        let r = a.holding(&mut [], |a| a.call(callee, Value::Undefined, args)).0;
        self.finished(a, job, after, r).map(|()| None)
    }

    fn opened<'scope>(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>]) -> Option<State<'scope>> {
        let closure = callee.as_object()?.closure()?;
        let loaded = self.code(&closure);
        (!loaded.class_constructor).then(|| self.state_for(a, loaded, closure, callee, Value::Undefined, Args::Values(args), Opening::Call))
    }

    fn next_running<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<Next<'scope>, Error> {
        loop {
            if let Some(evaluation) = &mut job.evaluation {
                let Some(body) = a.next_module(evaluation)? else {
                    job.evaluation = None;
                    continue;
                };
                if let Some(next) = self.calling(a, job, body.into(), &[], After::Module)? {
                    return Ok(next);
                }
                continue;
            }
            match &mut job.work {
                Work::Script { .. } => {
                    let Work::Script { module, file, text } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a script") };
                    let main = self.load_script(a.mc, module, &file, text);
                    return Ok(Next::Run(Execution { state: self.script_state(a, main)?, after: After::Value }));
                }
                Work::Module { .. } => {
                    let Work::Module { text, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a module") };
                    let module = self.load_module(a, &file, &text)?;
                    Self::link(a, module, &mut Vec::new())?;
                    job.evaluation = Some(a.start_evaluation(module));
                    let promise = a.evaluation_promise(module);
                    a.set_promise_handled(promise, true);
                    job.entry = Some(a.global(promise.into()));
                }
                Work::Entry { .. } => {
                    let Work::Entry { text, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("an entry module") };
                    let module = self.load_entry(a, &file, &text)?;
                    Self::link(a, module, &mut Vec::new())?;
                    a.check_evaluates_at_once(module)?;
                    job.evaluation = Some(a.start_evaluation(module));
                    job.work = Work::Default { module, file };
                }
                Work::Default { .. } => {
                    let Work::Default { module, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("an evaluated entry module") };
                    let namespace = a.evaluated_namespace(module)?;
                    let entry = a.get_named(namespace.into(), "default")?;
                    if !a.is_callable(entry) {
                        return Err(a.throw(ErrorKind::Type, &alloc::format!("{file}: an entry module's default export is a function that takes the host object")));
                    }
                    let host = a.host_object();
                    if let Some(next) = self.calling(a, job, entry, &[host.into()], After::Entry)? {
                        return Ok(next);
                    }
                }
                Work::Call { .. } => {
                    let Work::Call { callee, args } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a call") };
                    let callee = a.local(&callee);
                    let args: Vec<Value<'scope>> = args.iter().map(|v| a.local(v)).collect();
                    if let Some(next) = self.calling(a, job, callee, &args, After::Value)? {
                        return Ok(next);
                    }
                }
                Work::Settle { .. } => {
                    let Work::Settle { settle, resolve, reject } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a promise to settle") };
                    Self::settle(a, settle, &resolve, reject.as_ref())?;
                }
                Work::Drain => {
                    if *budget == Some(0) {
                        return Ok(Next::Paused);
                    }
                    *budget = budget.map(|b| b - 1);
                    let Some(next) = a.next_job() else {
                        job.work = Work::Spent;
                        return Ok(Next::Done);
                    };
                    if let Some(r) = self.job_running(a, job, next)? {
                        return Ok(Next::Run(r));
                    }
                }
                Work::Spent => return Ok(Next::Done),
            }
        }
    }

    fn settle(a: &mut Scope<'_, '_>, settle: j8framework::Settle, resolve: &Root<'p>, reject: Option<&Root<'p>>) -> Result<(), Error> {
        let (target, value) = match settle(a) {
            Ok(v) => (resolve, v),
            Err(Error::Exception) => (reject.ok_or(Error::Exception)?, a.take_exception()),
            Err(Error::Parked(ticket)) => {
                let _ = a.unpark(ticket);
                (reject.ok_or(Error::Exception)?, a.take_exception())
            }
            Err(e) => {
                let message = alloc::string::ToString::to_string(&e);
                let _ = a.throw(ErrorKind::Error, &message);
                (reject.ok_or(Error::Exception)?, a.take_exception())
            }
        };
        let f = a.local(target);
        a.call(f, Value::Undefined, &[value]).map(drop)
    }

    fn job_running<'scope>(&self, a: &mut Scope<'scope, '_>, all: &mut Job<'p>, job: j8framework::Job<'scope>) -> Result<Option<Execution<'scope>>, Error> {
        use j8framework::{Job as J, Reaction as R};
        match job {
            J::Reaction { reaction: R::Then { on_fulfilled, on_rejected, capability }, value, rejected } => {
                let handler = if rejected { on_rejected } else { on_fulfilled };
                if let Some(state) = self.opened(a, handler, &[value]) {
                    return Ok(Some(Execution { state, after: After::Reaction(capability) }));
                }
            }
            J::Reaction { reaction: R::Module { module, home }, value, rejected } if !a.is_elsewhere(home) => {
                all.evaluation = Some(a.module_settled(module, value, rejected)?);
                return Ok(None);
            }
            J::Import { module, promise, deferred: false } if !a.is_elsewhere(promise) => {
                all.evaluation = Some(a.start_import(module, promise));
                return Ok(None);
            }
            J::Reaction { reaction: R::Await { coroutine }, value, rejected } if !Self::coroutine(coroutine, |c| c.requests.is_some()) => {
                let promise = Self::coroutine(coroutine, |c| c.promise);
                let mode = if rejected { Resume::Throw } else { Resume::Next };
                return match self.resume_open(a, coroutine, mode, value) {
                    Ok(Resumed::Frame(state, _)) => Ok(Some(Execution { state, after: After::Await(coroutine) })),
                    Ok(Resumed::Step(step)) => a.driven(promise, Ok(step)).map(|()| None),
                    Err(e) => a.driven(promise, Err(e)).map(|()| None),
                };
            }
            _ => {}
        }
        a.run_job_safe(job)?;
        Ok(None)
    }

    fn finished<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, after: After<'scope>, r: Result<Value<'scope>, Error>) -> Result<(), Error> {
        match after {
            After::Value => job.value = Some(a.global(r?)),
            After::Module => {
                let Some(evaluation) = &mut job.evaluation else { unreachable!("a module's body ran") };
                a.module_ran(evaluation, r)?;
            }
            After::Entry => job.entry = Some(a.global(r?)),
            After::Reaction(capability) => a.reacted(capability, r)?,
            After::Await(co) => {
                let promise = Self::coroutine(co, |c| c.promise);
                let step = self.resume_close(a, co, r);
                a.driven(promise, step)?;
            }
        }
        Ok(())
    }

    pub fn eval(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        self.run_to_end(isolate, cx, src, j8framework::ScriptKind::Classic)
    }

    pub fn eval_module(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        self.run_to_end(isolate, cx, src, j8framework::ScriptKind::Module)
    }

    pub fn run_to_end(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
        kind: j8framework::ScriptKind,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        let mut job = self.start(src, kind)?;
        loop {
            if let Some(g) = self.resume(isolate, cx, &mut job, &mut j8framework::Quota::from(Self::SLICE))? {
                return Ok(g);
            }
        }
    }
}

#[cfg(test)]
mod fresh_trees_tests {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Debug)]
    struct CountingDeferred {
        releases: Arc<AtomicUsize>,
    }

    impl j8bytecode::Deferred for CountingDeferred {
        fn compile(&self) -> CodeUnit {
            CodeUnit::default()
        }

        fn release(&self) {
            self.releases.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn entry(id: u32, text_len: usize) -> (FreshTree, Arc<AtomicUsize>) {
        let releases = Arc::new(AtomicUsize::new(0));
        let deferred: Arc<dyn j8bytecode::Deferred> = Arc::new(CountingDeferred { releases: Arc::clone(&releases) });
        (FreshTree { main: FuncId(id), deferred, estimated_bytes: FreshTrees::estimate_bytes(text_len) }, releases)
    }

    #[test]
    fn retains_within_budget_and_evicts_fifo() {
        let mut trees = FreshTrees::default();
        let mut to_release = Vec::new();
        // Each 4 MiB source estimates to 32 MiB AST; two fit exactly in the 64 MiB budget.
        let (a, rel_a) = entry(1, 4 << 20);
        let (b, rel_b) = entry(2, 4 << 20);
        let (c, rel_c) = entry(3, 1 << 20);
        trees.retain_or_evict(a, &mut to_release);
        trees.retain_or_evict(b, &mut to_release);
        assert!(to_release.is_empty());
        assert_eq!(trees.retained_bytes, 64 << 20);

        // Adding a 3rd script (8 MiB estimated) exceeds 64 MiB and evicts oldest (`a`).
        trees.retain_or_evict(c, &mut to_release);
        assert_eq!(to_release.len(), 1);
        for d in to_release.drain(..) {
            d.release();
        }
        assert_eq!(rel_a.load(Ordering::Relaxed), 1);
        assert_eq!(rel_b.load(Ordering::Relaxed), 0);
        assert_eq!(rel_c.load(Ordering::Relaxed), 0);
        assert_eq!(trees.retained_bytes, 40 << 20);

        // Oversized single script (> 64 MiB estimated) is released immediately without evicting existing entries.
        let (huge, rel_huge) = entry(4, 9 << 20);
        trees.retain_or_evict(huge, &mut to_release);
        for d in to_release.drain(..) {
            d.release();
        }
        assert_eq!(rel_huge.load(Ordering::Relaxed), 1);
        assert_eq!(rel_b.load(Ordering::Relaxed), 0);
        assert_eq!(rel_c.load(Ordering::Relaxed), 0);

        // Dropping `FreshTrees` releases all remaining retained trees.
        drop(trees);
        assert_eq!(rel_b.load(Ordering::Relaxed), 1);
        assert_eq!(rel_c.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn deduplicates_reloaded_script_and_clears_on_take_retained() {
        let mut trees = FreshTrees::default();
        let mut to_release = Vec::new();
        let releases = Arc::new(AtomicUsize::new(0));
        let deferred: Arc<dyn j8bytecode::Deferred> = Arc::new(CountingDeferred { releases: Arc::clone(&releases) });
        let bytes = FreshTrees::estimate_bytes(1 << 20);
        trees.retain_or_evict(FreshTree { main: FuncId(1), deferred: Arc::clone(&deferred), estimated_bytes: bytes }, &mut to_release);
        trees.retain_or_evict(FreshTree { main: FuncId(2), deferred, estimated_bytes: bytes }, &mut to_release);
        assert!(to_release.is_empty());
        assert_eq!(trees.retained.len(), 1);
        assert_eq!(trees.retained_bytes, bytes);

        trees.take_retained(&mut to_release);
        assert!(trees.retained.is_empty());
        assert_eq!(trees.retained_bytes, 0);
        assert_eq!(to_release.len(), 1);
        to_release.pop().expect("one retained entry").release();
        assert_eq!(releases.load(Ordering::Relaxed), 1);
    }
}
