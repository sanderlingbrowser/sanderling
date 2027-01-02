//! The interface of an optimizing tier: when the interpreters of JavaScript and WebAssembly ask it, the view of a
//! JavaScript function and its feedback it compiles from, and the frames it hands back when it deoptimizes.
//!
//! Registers are the frame's window (Discussion #153, 5a): compiled code reads `r0…` from it when it is entered and,
//! when it deoptimizes, writes every register of every frame it had inlined back into windows of the value stack.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;

use j8bytecode::{Code, Constant, Insn, Op};
use j8framework::{Closure, Error, FuncId, JsEnv, JsObject, Scope, ScriptText, ShapeKey, Value};

pub use crate::ic::{CallSeen, GlobalFeedback, PropertyFeedback, StringFeedback, TypeHistory};
use crate::{Budget, Executor, Frame, Loaded, LoadedRef, Machine, MachineJob, NO_IC, NO_RESULT, State, WasmJitFunction, WasmMachine};

/// An optimizing tier, for JavaScript and WebAssembly.
///
/// A JavaScript function's machine code runs on the interpreter's frame and may give it back at any instruction, so the
/// tier runs it itself; a WebAssembly function's is a plain function, which the executor calls.
pub trait Tier {
    /// The number of calls or loop back-edges after which a function is compiled.
    fn threshold(&self) -> u32;

    /// The running frame has just been entered (its `pc` is 0) and its function is hot: run it, or decline.
    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered;

    /// The running frame took the back edge of the loop instruction `at` and the loop is hot: continue it in
    /// compiled code from the loop's header, or decline.
    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered;

    /// The machine code of WebAssembly function `f`, which is hot. It is asked for again until it is there or never will
    /// be.
    fn wasm(&self, _f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        Compiled::Never
    }

    /// Where the machine code of the script `text` from `address` lasts longer than the script does, if anywhere.
    fn shelf(&self, _address: &str, _text: &ScriptText) -> Option<Arc<dyn Shelf>> {
        None
    }

    /// The machine code of the engine's own script with the functions in place of native ones, which each page loads anew.
    fn own_shelf(&self) -> Option<Arc<dyn Shelf>> {
        None
    }

    /// How often functions of JavaScript get hot before the first one is compiled: code that runs only for a moment, as
    /// that of most pages does, is done before compiling pays. It does not hold for scripts whose machine code
    /// [lasts](Shelf::lasts).
    fn patience(&self) -> u32 {
        0
    }

    /// Compiles a function of JavaScript that is hot, now or on another thread, and hands over the outcome with
    /// [`MachineJob::install`]. False if it never will.
    fn script(&self, _job: MachineJob) -> bool {
        false
    }

    /// Compiles a function for the pages that load its script after this one, when there is nothing else to do: see [`MachineJob::for_later`].
    fn script_later(&self, _job: MachineJob) {}

    /// A function that waits for its machine code still runs often: the job with this [`MachineJob::key`] is to come before others.
    fn hurry(&self, _key: usize) {}
}

/// What the machine code of a function goes by that its bytecode does not say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nature {
    /// The function takes only objects as they are for `this`.
    pub wraps_this: bool,
    /// It is a constructor whose parent makes the object.
    pub derived: bool,
}

/// The machine code of scripts from before they were loaded this time.
pub trait Shelf: Send + Sync {
    /// Whether it is there for the next run of the program too, so that compiling early pays.
    fn lasts(&self) -> bool;

    /// That of a function, if it is there. If not, how many pages looked for it before this one.
    ///
    /// # Errors
    /// There is none.
    fn find(&self, code: &Code, nature: Nature) -> Result<Machine, u32>;

    /// Whether it is for the page that loads the script, and keeps what is made for that after the page is gone. If not, it is for the pages after this one.
    fn keeps(&self) -> bool;

    /// For the tier it is of.
    fn as_any(self: Arc<Self>) -> Arc<dyn core::any::Any + Send + Sync>;
}

/// What there is of a piece of machine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compiled<T> {
    Ready(T),
    /// It is being compiled.
    Later,
    /// It is being compiled, or there is none: `WasmJitFunction::install` says so. Not asked for again.
    Coming,
    Never,
}

/// What the tier did with a frame.
#[derive(Debug)]
pub enum Tiered {
    /// Nothing: the interpreter goes on.
    Interpret,
    /// It ran: the frames to continue are on the stack (see `Entry::returned` and `Entry::resume`).
    Resumed,
    Threw(Error),
}

/// Isolate-thread view of a loaded function; `!Send` and `!Sync` because lazy execution data and feedback cells are
/// only modified or inspected on the isolate thread.
///
/// ```compile_fail,E0277
/// fn assert_send<T: Send>() {}
/// assert_send::<j8executor::JitFunction<'_>>();
/// ```
#[derive(Clone, Copy)]
pub struct Function<'e>(&'e Loaded, core::marker::PhantomData<*const ()>);

/// The scope of a context the function creates: the shape and the number of slots.
#[derive(Clone, Copy, Debug)]
pub struct ScopeLayout {
    pub shape: j8framework::ShapeId,
    pub slots: usize,
}

impl<'e> Function<'e> {
    pub fn id(self) -> FuncId {
        self.0.id
    }

    pub fn code(self) -> &'e Code {
        self.0.bytecode()
    }

    pub fn len(self) -> usize {
        self.0.bytecode().insns.len()
    }

    pub fn is_empty(self) -> bool {
        self.0.bytecode().insns.is_empty()
    }

    pub fn insn(self, pc: usize) -> Insn {
        self.0.bytecode().insns[pc]
    }

    /// The number of declared parameters, `r2…`.
    pub fn params(self) -> usize {
        usize::from(self.0.bytecode().params)
    }

    /// The number of registers of a frame, at least `r0`, `r1` and the parameters.
    pub fn registers(self) -> usize {
        usize::from(self.0.bytecode().registers).max(2 + self.params())
    }

    pub fn constant(self, k: usize) -> Option<&'e Constant> {
        self.0.bytecode().constants.get(k)
    }

    /// The name constant `k`, empty when it is not a string.
    pub fn name(self, k: usize) -> &'e str {
        Executor::name_at(self.0, k)
    }

    fn feedback_of(self, pc: usize, ops: &[Op]) -> Option<usize> {
        let p = self.0.prepared.get()?;
        let op = self.0.bytecode().insns.get(pc)?.op()?;
        let i = *p.feedback.get(pc)?;
        (ops.contains(&op) && i != NO_IC).then_some(i as usize)
    }

    const PROPERTY: [Op; 5] = [Op::GetNamed, Op::SetNamed, Op::SetNamedSloppy, Op::DefineNamed, Op::CallNamed];

    const GLOBAL: [Op; 5] = [Op::LoadGlobal, Op::LoadGlobalTypeof, Op::StoreGlobal, Op::StoreGlobalSloppy, Op::CallGlobal];

    /// The property feedback of the named access at `pc`: a named load or store, or the method load of a named call.
    pub fn property(self, pc: usize) -> Option<PropertyFeedback> {
        let i = self.feedback_of(pc, &Self::PROPERTY)?;
        self.0.prepared.get()?.ics.get(i)?.feedback()
    }

    /// The feedback of a named load at `pc` from a string.
    pub fn string_property(self, pc: usize) -> Option<StringFeedback> {
        let i = self.feedback_of(pc, &Self::PROPERTY)?;
        self.0.prepared.get()?.ics.get(i)?.string_feedback()
    }

    /// The global feedback of the global access at `pc`.
    pub fn global(self, pc: usize) -> Option<GlobalFeedback> {
        let i = self.feedback_of(pc, &Self::GLOBAL)?;
        self.0.prepared.get()?.globals.get(i)?.feedback()
    }

    /// The operand and result types the arithmetic or compare instruction at `pc` has seen (`TypeHistory` bits), 0
    /// when it has none or never ran.
    pub fn types(self, pc: usize) -> u8 {
        let Some(p) = self.0.prepared.get() else { return 0 };
        let Some(op) = self.0.bytecode().insns.get(pc).and_then(|w| w.op()) else { return 0 };
        if op.spec().feedback() != j8bytecode::FeedbackKind::TypeHistory {
            return 0;
        }
        p.types.get().and_then(|t| t.get(p.feedback[pc] as usize)).map_or(0, TypeHistory::seen)
    }

    /// What the call at `pc` has called.
    pub fn call(self, pc: usize) -> CallSeen {
        self.0.prepared.get().and_then(|p| p.call_ic(pc)).map_or(CallSeen::None, crate::ic::CallIc::seen)
    }

    /// The number of times the loop instruction at `pc` took its back edge.
    pub fn loop_count(self, pc: usize) -> u32 {
        let Some(p) = self.0.prepared.get() else { return 0 };
        match self.0.bytecode().insns.get(pc).and_then(|w| w.op()) {
            Some(Op::JumpLoop | Op::LoopInc) => p.loop_counter(pc).get(),
            _ => 0,
        }
    }

    /// The shape an object literal built from boilerplate `k` had.
    pub fn literal_shape(self, k: usize) -> Option<ShapeKey> {
        self.0.prepared.get()?.literals.get()?.get(k)?.get()
    }

    pub fn scope(self, k: usize) -> Option<ScopeLayout> {
        let (shape, n) = self.0.scope_shape(k)?;
        Some(ScopeLayout { shape, slots: n as usize })
    }

    pub fn function_scope(self) -> Option<j8framework::ShapeId> {
        self.0.body().scope
    }

    /// The feedback of `prototype` loads from the function: what `new` reads.
    pub fn prototype(self) -> Option<PropertyFeedback> {
        self.0.prototype.get()?.feedback()
    }

    pub fn instance_size(self) -> usize {
        usize::from(self.0.instance_size.get())
    }

    /// Neither a class constructor, a generator, an async function nor a function that keeps its arguments or
    /// extends its scope: a frame of it is only its registers.
    pub fn plain(self) -> bool {
        !self.0.class_constructor && self.registers_only()
    }

    /// Neither a generator, an async function nor a function that keeps its arguments, extends its scope or catches:
    /// a frame of it is its registers and its header, so a deoptimization can rebuild it (a class constructor may be
    /// one).
    pub fn registers_only(self) -> bool {
        let l = self.0;
        !(l.generator || l.asynchronous || l.extension || l.prepared().keeps_args) && l.bytecode().handlers.is_empty()
    }

    pub fn has_handlers(self) -> bool {
        !self.0.bytecode().handlers.is_empty()
    }

    pub fn extension(self) -> bool {
        self.0.extension
    }

    pub fn constructs(self) -> bool {
        self.0.constructs
    }

    pub fn class_constructor(self) -> bool {
        self.0.class_constructor
    }

    pub fn derived(self) -> bool {
        self.0.derived
    }

    /// A sloppy function: an undefined or null receiver becomes the global object.
    pub fn wraps_this(self) -> bool {
        self.0.wraps_this.get()
    }

    pub fn strict(self) -> bool {
        self.0.strict
    }

    /// The tier's word for the function: whether it is hot, compiled or never to be compiled is the tier's business.
    pub fn tier_word(self) -> &'e Cell<u32> {
        &self.0.tier
    }

    pub fn is_prepared(self) -> bool {
        self.0.prepared.get().is_some()
    }
}

/// A frame the tier hands back: the registers of its window, the instruction to continue at and, for a frame the
/// tier had inlined, how its caller called it.
pub struct DeoptFrame<'scope> {
    pub func: FuncId,
    pub pc: usize,
    /// `r0…`: the callee, the receiver, the parameters, then the rest.
    pub regs: Vec<Value<'scope>>,
    /// The number of arguments, `usize::MAX` when the frame keeps the one it had.
    pub argc: usize,
    /// new.target and the constructed `this` when the frame constructs.
    pub construct: Option<(Value<'scope>, Value<'scope>)>,
}

/// The interpreter's state while the tier runs a frame.
pub struct Entry<'r, 'scope, 'x, 'b, 'p> {
    pub(crate) exe: &'r Executor<'p>,
    pub(crate) a: &'r mut Scope<'scope, 'x>,
    pub(crate) st: &'r mut State<'scope>,
    pub(crate) budget: &'r mut Budget<'b>,
}

impl<'r, 'scope, 'x, 'p> Entry<'r, 'scope, 'x, '_, 'p> {
    pub fn executor(&self) -> &'r Executor<'p> {
        self.exe
    }

    pub fn scope(&mut self) -> &mut Scope<'scope, 'x> {
        self.a
    }

    pub fn function(&self) -> Function<'r> {
        Function(unsafe { self.st.f().loaded.get() }, core::marker::PhantomData)
    }

    /// `r0` of the running frame. The window holds `Function::registers` values and stays in place while the tier
    /// runs, until it calls `returned` or `resume`.
    pub fn window(&mut self) -> *mut Value<'scope> {
        let base = self.st.f().base;
        self.st.regs.as_mut_ptr().wrapping_add(base)
    }

    /// new.target and the constructed `this` of the running frame: the frame header (5b).
    pub fn header(&mut self) -> *mut Value<'scope> {
        let side = self.st.f().side;
        self.st.side.as_mut_ptr().wrapping_add(side)
    }

    pub fn constructing(&self) -> bool {
        self.st.f().construct
    }

    pub fn argc(&self) -> usize {
        self.st.f().argc
    }

    pub fn depth(&self) -> usize {
        self.st.level()
    }

    /// Charges what is owed (`Executor::owe`); true when the execution has to stop for an interrupt, a collection or a
    /// pause.
    pub fn halts(&mut self) -> bool {
        self.exe.charge_owed(self.a, self.budget);
        if self.budget.stop.is_set() { self.budget.refill() } else { self.budget.spent() }
    }

    /// The running frame returned `v` at its `return` instruction `pc`: the interpreter runs that instruction with
    /// `v` in its register. The other registers still hold what they did when machine code took over; nothing reads
    /// them again, so they are cleared: a collection before that instruction would keep what they refer to.
    pub fn returned(&mut self, pc: usize, v: Value<'scope>) {
        let f = *self.st.f();
        let w = unsafe { f.loaded.get() }.bytecode().insns[pc];
        self.st.regs[f.base..f.top()].fill(Value::Undefined);
        self.st.regs[f.base + usize::from(w.a())] = v;
        let top = self.st.f_mut();
        top.pc = pc;
        top.insn = pc;
        // Machine code has charged it
        self.budget.tick += 1;
    }

    /// Continues the running frame as `frames[0]` and pushes the frames it had inlined, innermost last.
    pub fn resume(&mut self, frames: Vec<DeoptFrame<'scope>>) {
        let mut it = frames.into_iter();
        if let Some(first) = it.next() {
            let f = *self.st.f();
            Executor::fill(self.st, &f, first);
        }
        for d in it {
            self.exe.push_deopt(self.a, self.st, d);
        }
    }
}

impl Executor<'_> {
    /// Writes `d` into the frame `f` and continues it at `d.pc`.
    fn fill<'scope>(st: &mut State<'scope>, f: &Frame, d: DeoptFrame<'scope>) {
        let end = (f.base + d.regs.len()).min(f.top());
        st.regs[f.base..end].copy_from_slice(&d.regs[..end - f.base]);
        if let Some((nt, this)) = d.construct {
            st.side[f.side + Frame::NEW_TARGET] = nt;
            st.side[f.side + Frame::THIS] = this;
        }
        let top = st.f_mut();
        (top.pc, top.insn) = (d.pc, d.pc);
        if d.argc != usize::MAX {
            top.argc = d.argc;
        }
    }

    /// Pushes the frame of a call the tier had inlined into the running frame: the call instruction is the one
    /// before the caller's `pc`, and the callee's window starts at its `base`.
    fn push_deopt<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, d: DeoptFrame<'scope>) {
        let caller = *st.f();
        let call = unsafe { caller.loaded.get() }.bytecode().insns[caller.pc - 1];
        let (base, ret) = match call.op() {
            Some(Op::Call | Op::Construct) => (usize::from(call.b()), usize::from(call.d())),
            _ => (usize::from(call.b()), usize::from(call.b())),
        };
        self.push_frame(a, st, caller.base + base, caller.base + ret, d);
    }

    /// Pushes a frame of `d.func` with its window at `base` (`r0` need not hold the closure any more: the function
    /// may have reused it).
    fn push_frame<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, base: usize, ret: usize, d: DeoptFrame<'scope>) {
        let l = self.function(d.func);
        a.profiler.enter(d.func);
        let top = base + usize::from(l.bytecode().registers).max(2 + usize::from(l.bytecode().params));
        if st.regs.len() < top {
            st.regs.resize(top, Value::Undefined);
        }
        st.regs.truncate(top);
        let side = st.side.len();
        let (nt, this) = d.construct.unwrap_or((Value::Undefined, Value::Uninit));
        st.side.extend_from_slice(&[nt, this]);
        let ret = st.result(ret);
        let f = Frame { func: d.func, loaded: LoadedRef::from(l), pc: d.pc, insn: d.pc, base, registers: top - base, ret, side, argc: d.argc, note: Frame::SLOW, construct: d.construct.is_some() };
        st.frames.push(f);
        Self::fill(st, &f, d);
    }

    /// Runs `frames` (outermost first) in the interpreter, as a fresh execution: what a tier that runs outside any
    /// interpreter frame (a native call) does when it deoptimizes. With `throw`, the innermost frame throws it.
    pub fn resume_frames<'scope>(&self, a: &mut Scope<'scope, '_>, frames: Vec<DeoptFrame<'scope>>, throw: Option<Value<'scope>>) -> Result<Value<'scope>, Error> {
        let level = self.deeper(a)?;
        let mut st = self.state(a);
        let mut it = frames.into_iter();
        let Some(first) = it.next() else { return Ok(Value::Undefined) };
        self.push_frame(a, &mut st, 0, NO_RESULT, first);
        for d in it {
            self.push_deopt(a, &mut st, d);
        }
        if let Some(v) = throw {
            if !a.mc.rethrown() {
                self.note_thrower(&st, v);
            }
            if !Self::unwind(&mut st, v) {
                self.recycle(a, st);
                return Err(a.rethrow(v));
            }
        }
        self.run_frame(a, st, level)
    }

    /// Runs `f` as a raw frame: machine code may hold values a collection would not see while a native it calls
    /// makes a safe call, so a collection waits until it is left.
    pub fn jit_raw<R>(&self, stop: &j8framework::Termination, f: impl FnOnce() -> R) -> R {
        let _raw = self.raw_frame(stop);
        f()
    }

    pub fn jit_function(&self, f: FuncId) -> Function<'_> {
        Function(self.function(f), core::marker::PhantomData)
    }

    pub fn jit_closure_function(&self, c: &Closure<'_>) -> Function<'_> {
        Function(self.code(c), core::marker::PhantomData)
    }

    pub fn jit_live_function(&self, f: FuncId) -> Option<Function<'_>> {
        self.live_function(f).map(|l| Function(l, core::marker::PhantomData))
    }

    /// Keeps `shapes` and the code of `codes` alive as long as `f` is: the tier's code for `f` relies on them.
    pub fn jit_keep(&self, f: FuncId, shapes: &[ShapeKey], codes: &[FuncId]) {
        let Some(l) = self.live_function(f) else { return };
        let mut relied = l.relied.get_or_init(Box::default).borrow_mut();
        relied.shapes.extend_from_slice(shapes);
        relied.codes.extend(codes.iter().filter_map(|&c| self.live_function(c)).map(Loaded::code));
    }

    pub fn jit_create_closure<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        self.create_closure(a, self.function(f), k, env)
    }

    pub fn jit_object_literal<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize) -> JsObject<'scope> {
        Self::object_literal(a, self.function(f), k)
    }

    pub fn jit_regexp_literal<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, k: usize, bits: u16) -> Result<Value<'scope>, Error> {
        Self::regexp_literal(a, self.function(f), k, bits)
    }

    pub fn jit_constant<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize) -> Value<'scope> {
        Self::pool_value(a, self.function(f), k)
    }

    /// Loads global `#k` through the global feedback of the instruction at `pc`.
    pub fn jit_global_load<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, pc: usize, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        let l = self.function(f);
        let w = l.bytecode().insns[pc];
        let k = if w.op() == Some(Op::CallGlobal) { usize::from(w.d()) } else { w.imm32() as usize };
        let name = Self::name_at(l, k);
        self.global_load(a, l.prepared().global_ic(pc), name, inside_typeof)
    }

    /// Stores `v` in the global that the store at `pc` of `f` names.
    pub fn jit_global_store<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, pc: usize, v: Value<'scope>) -> Result<(), Error> {
        let l = self.function(f);
        let w = l.bytecode().insns[pc];
        let name = Self::name_at(l, w.imm32() as usize);
        self.global_store(a, l.prepared().global_ic(pc), name, v, w.op() == Some(Op::StoreGlobal))
    }
}

impl Executor<'_> {
    /// The running frame was just entered: lets the tier run it once its function is hot.
    #[inline(never)]
    pub(crate) fn tier_enter<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>) -> Result<bool, Error> {
        let Some(t) = &self.tier else { return Ok(false) };
        let l: &Loaded = unsafe { st.f().loaded.get() };
        // The top level of a script, module or eval stays interpreted, as it did when only calls entered the tier: a
        // native it calls (eval, a host's runScript) would otherwise run under the tier's raw frame for as long as it
        // runs, and its safe calls could never collect.
        if l.id.0 == l.base + j8bytecode::Unit::MAIN {
            return Ok(false);
        }
        let n = l.calls.get().saturating_add(1);
        l.calls.set(n);
        if l.tier.get() == 0 && n < t.threshold() {
            return Ok(false);
        }
        let raw = self.raw_frame(a.stop);
        let r = t.enter(&mut Entry { exe: self, a, st, budget });
        drop(raw);
        budget.poll_soon();
        match r {
            Tiered::Interpret => Ok(false),
            Tiered::Resumed => Ok(true),
            Tiered::Threw(e) => Err(e),
        }
    }

    /// The running frame took the back edge of loop instruction `at`: lets the tier continue it once the loop is
    /// hot.
    #[inline(never)]
    pub(crate) fn tier_osr<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>, count: u32, at: usize) -> Result<bool, Error> {
        let Some(t) = &self.tier else { return Ok(false) };
        if count < t.threshold() {
            return Ok(false);
        }
        let raw = self.raw_frame(a.stop);
        let r = t.osr(&mut Entry { exe: self, a, st, budget }, at);
        drop(raw);
        budget.poll_soon();
        match r {
            Tiered::Interpret => Ok(false),
            Tiered::Resumed => Ok(true),
            Tiered::Threw(e) => Err(e),
        }
    }
}
