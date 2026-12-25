//! The machine-code tier of WebAssembly: what the executor gives a JIT (`Tier::wasm`) and how it runs what comes back.
//!
//! Machine code keeps a function's registers in its own native frame. It takes its inputs from an `io` buffer (the
//! parameter words on a call, every register on OSR), the first `WasmCtx::PARAMS` parameter words also in
//! registers, and leaves the result words in `io`. Whatever it does not
//! compile itself it hands back through the callbacks below, `step` above all: the interpreter runs that one
//! instruction over the registers, which the machine code passes by address.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::{Compiled, Tier};

use super::entity::{Code, Ptr, WasmFunc, WasmInstance};
use super::{Activation, WasmStore, WasmTrap};

#[cfg(all(windows, target_arch = "x86_64"))]
macro_rules! native {
    ($(#[$m:meta])* $v:vis fn $name:ident<$($l:lifetime),*>($($p:tt)*) -> $ret:ty $body:block) => { $(#[$m])* $v extern "sysv64" fn $name<$($l),*>($($p)*) -> $ret $body };
    (type $name:ident = fn($($p:ty),*) -> $ret:ty;) => { type $name = unsafe extern "sysv64" fn($($p),*) -> $ret; };
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
macro_rules! native {
    ($(#[$m:meta])* $v:vis fn $name:ident<$($l:lifetime),*>($($p:tt)*) -> $ret:ty $body:block) => { $(#[$m])* $v extern "C" fn $name<$($l),*>($($p)*) -> $ret $body };
    (type $name:ident = fn($($p:ty),*) -> $ret:ty;) => { type $name = unsafe extern "C" fn($($p),*) -> $ret; };
}

native! { type Entry = fn(*mut u8, *mut u64, u64, u64, u64, u64, u64, u64) -> u64; }

/// The state machine code reads and writes through its first argument. The fields up to `globals` are at the
/// offsets the `WasmCtx::…` constants give.
#[repr(C)]
pub struct WasmCtx<'a, 'scope> {
    /// The instructions left to run until the next look at what was used; below zero when more ran. First, as in
    /// `j8ir::Shared`.
    budget: i64,
    mem_base: u64,
    mem_len: u64,
    status: u64,
    trap: u64,
    /// The lowest native stack address machine code calls machine code from (0 outside machine code).
    limit: u64,
    osr: u64,
    globals: u64,
    store: *mut WasmStore<'a, 'scope>,
    instance: *const WasmInstance<'scope>,
    /// Behind `globals`: the address of each global's word, 0 for a reference or a `v128` (the collector may move
    /// globals, so it is rebuilt whenever machine code is entered or comes back from a callback).
    cells: Vec<u64>,
    /// What `budget` was when what was used was last taken.
    granted: i64,
}

const _: () = assert!(core::mem::offset_of!(WasmCtx<'_, '_>, budget) == 0 && core::mem::offset_of!(WasmCtx<'_, '_>, globals) == 56);

/// The layout of `WasmCtx` and the statuses machine code returns.
impl WasmCtx<'_, '_> {
    pub const BUDGET: i32 = 0;
    pub const MEM_BASE: i32 = 8;
    pub const MEM_LEN: i32 = 16;
    pub const STATUS: i32 = 24;
    pub const TRAP: i32 = 32;
    pub const LIMIT: i32 = 40;
    pub const OSR: i32 = 48;
    pub const GLOBALS: i32 = 56;
    pub const RETURNED: u64 = 0;
    pub const TRAPPED: u64 = 1;
    pub const THREW: u64 = 2;
    pub const OUT_OF_BOUNDS: u64 = WasmTrap::OutOfBoundsMemory as u64;
    pub const UNSUPPORTED: u64 = WasmTrap::Unsupported as u64;
    /// How much native stack machine code may take below the outermost entry before calls go through the
    /// interpreter.
    const DEPTH: u64 = 256 * 1024;
    /// The parameter words an entry also takes in registers.
    pub const PARAMS: usize = 6;
    /// The instructions that run between two looks at what was used.
    const CHUNK: i64 = 8192;
    /// The bytes an instruction on a stretch of memory moves for the price of one more instruction.
    pub(super) const BYTES: usize = 16;
    const INLINE_IO: usize = 16;
}

impl<'a, 'scope> WasmCtx<'a, 'scope> {
    fn new() -> Self {
        Self {
            budget: Self::CHUNK,
            mem_base: 0,
            mem_len: 0,
            status: 0,
            trap: 0,
            limit: 0,
            osr: 0,
            globals: 0,
            store: core::ptr::null_mut(),
            instance: core::ptr::null(),
            cells: Vec::new(),
            granted: Self::CHUNK,
        }
    }

    /// Charges the instruction about to run.
    #[inline]
    pub(super) fn charge(&mut self) {
        self.budget -= 1;
    }

    /// Takes a charge back.
    pub(super) fn refund(&mut self) {
        self.budget += 1;
    }

    #[inline]
    pub(super) fn is_spent(&self) -> bool {
        self.budget <= 0
    }

    /// Charges work worth `n` instructions.
    pub(super) fn work(&mut self, n: usize) {
        self.budget = self.budget.saturating_sub_unsigned(n as u64);
    }

    /// Has the next look at the budget find it spent; what was used stays noted.
    pub(super) fn poll_soon(&mut self) {
        if self.budget > 0 {
            self.granted -= self.budget;
            self.budget = 0;
        }
    }

    /// The instructions that ran since the last call.
    pub(super) fn take_used(&mut self) -> usize {
        let used = self.granted.saturating_sub(self.budget);
        (self.budget, self.granted) = (Self::CHUNK, Self::CHUNK);
        usize::try_from(used).unwrap_or(0)
    }

    /// The store running the machine code.
    ///
    /// # Safety
    /// Only while machine code runs: `run` set `store` from the store that called it, which outlives the call.
    unsafe fn store<'s>(&self) -> &'s mut WasmStore<'a, 'scope> {
        unsafe { &mut *self.store }
    }

    /// The instance of the running function.
    ///
    /// # Safety
    /// As `store`: the instance is rooted by the call that entered it.
    unsafe fn instance(&self) -> &'scope WasmInstance<'scope> {
        unsafe { &*self.instance }
    }

    fn enter(&mut self, instance: &WasmInstance<'scope>) {
        self.instance = core::ptr::from_ref(instance);
        self.refresh();
    }

    /// Reloads memory 0's base and length, which a call may have grown, and where the globals are.
    fn refresh(&mut self) {
        if self.instance.is_null() {
            return;
        }
        let instance = unsafe { self.instance() };
        self.cells.clear();
        self.cells.extend(instance.globals.iter().map(|g| match g.get().map(j8framework::paragc::ScopeLocal::get) {
            Some(g) if !matches!(g.ty.content, j8bytecode::WasmValType::Ref(_) | j8bytecode::WasmValType::V128) => g.value.as_ptr() as usize as u64,
            _ => 0,
        }));
        self.globals = self.cells.as_ptr() as usize as u64;
        let m = instance.memories.first().and_then(j8framework::GcSlot::get);
        let (base, len) = m.map_or((0, 0), |m| {
            let d = m.get().data();
            (d.as_mut_ptr() as usize as u64, d.len() as u64)
        });
        self.mem_base = base;
        self.mem_len = len;
    }

    /// Whether the native stack is too deep to enter machine code.
    fn deep(&self) -> bool {
        self.limit != 0 && here() < self.limit
    }

    fn status(&mut self, r: Result<(), WasmTrap>) -> u64 {
        match r {
            Ok(()) => WasmCtx::RETURNED,
            Err(WasmTrap::Exception) => {
                self.status = WasmCtx::THREW;
                WasmCtx::THREW
            }
            Err(t) => {
                self.trap = t as u64;
                self.status = WasmCtx::TRAPPED;
                WasmCtx::TRAPPED
            }
        }
    }
}

/// About where the native stack is.
fn here() -> u64 {
    let x = 0u8;
    core::hint::black_box(&raw const x) as usize as u64
}

/// Runs machine code `entry` over `io`, of which `inputs` words are set.
///
/// # Safety
/// `entry` is an entry of machine code and `io` holds what it reads and writes.
unsafe fn enter(entry: u64, ctx: *mut WasmCtx<'_, '_>, io: *mut u64, inputs: usize) -> u64 {
    let mut p = [0u64; WasmCtx::PARAMS];
    let n = inputs.min(WasmCtx::PARAMS);
    p[..n].copy_from_slice(unsafe { core::slice::from_raw_parts(io, n) });
    let run: Entry = unsafe { core::mem::transmute::<usize, Entry>(usize::try_from(entry).unwrap_or(0)) };
    unsafe { run(ctx.cast(), io, p[0], p[1], p[2], p[3], p[4], p[5]) }
}

/// What keeps machine code where it is.
pub type WasmMemoryOwner = alloc::boxed::Box<dyn core::any::Any + Send + Sync>;

/// A function as a JIT sees it, with the addresses of the callbacks its machine code may call.
pub struct WasmJitFunction<'a> {
    pub code: &'a j8bytecode::Code,
    /// Keeps the function, whose address is `this`, and all this refers to: held while it is compiled elsewhere, so that no other
    /// function takes the address.
    pub owner: Arc<dyn core::any::Any + Send + Sync>,
    /// Parameter words.
    pub params: u32,
    /// Result words.
    pub results: u32,
    pub registers: u32,
    pub memory64: Option<bool>,
    /// Imported functions: function `i` below this is called through `call`, at or above it through
    /// `entries[i - imports]`, a word holding its machine entry once it has one.
    pub imports: u32,
    pub entries: u64,
    /// The type of each global of the module.
    pub globals: &'a [j8bytecode::WasmValType],
    /// The function's `Code`, which `step` takes.
    pub this: u64,
    pub step: u64,
    pub call: u64,
    pub global: u64,
    pub indirect: u64,
    pub call_ref: u64,
    pub poll: u64,
}

impl WasmJitFunction<'_> {
    /// The same, to compile on another thread.
    pub fn owned(&self) -> WasmJitFunction<'static> {
        let f = WasmJitFunction { owner: Arc::clone(&self.owner), ..*self };
        // SAFETY: what it refers to belongs to the function's `Code`, which `owner` keeps where it is.
        unsafe { core::mem::transmute::<WasmJitFunction<'_>, WasmJitFunction<'static>>(f) }
    }

    /// Gives the function its machine code, and what keeps that, or none if it cannot have any: the answer to `Compiled::Coming`, from any thread.
    pub fn install(&self, made: Option<(WasmMachine, WasmMemoryOwner)>) {
        let Some(code) = self.owner.downcast_ref::<Code>() else { return };
        let Some((machine, memory)) = made else {
            let _ = code.machine.get_or_init(WasmMachine::default);
            return;
        };
        // Only once for each function: `hot` asks for `Compiled::Coming` once.
        let mut memory = Some(memory);
        code.memory.get_or_init(|| memory.take().unwrap_or_else(|| unreachable!("called once")));
        let machine = *code.machine.get_or_init(|| machine);
        if let Some(cell) = code.entry() {
            cell.store(machine.call, Ordering::Release);
        }
    }
}

/// The entries of a compiled function: `call` with the parameter words in `io` (and the first `WasmCtx::PARAMS` of
/// them in registers), `osr` with every register in `io` and the instruction to resume at in `WasmCtx::osr`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasmMachine {
    pub call: u64,
    pub osr: u64,
}

const TRAPS: [WasmTrap; 20] = [
    WasmTrap::Unreachable,
    WasmTrap::IntegerDivideByZero,
    WasmTrap::IntegerOverflow,
    WasmTrap::InvalidConversion,
    WasmTrap::OutOfBoundsMemory,
    WasmTrap::OutOfBoundsTable,
    WasmTrap::UndefinedElement,
    WasmTrap::UninitializedElement,
    WasmTrap::IndirectCallTypeMismatch,
    WasmTrap::NullReference,
    WasmTrap::CallStackExhausted,
    WasmTrap::NullStructure,
    WasmTrap::NullArray,
    WasmTrap::NullI31,
    WasmTrap::CastFailure,
    WasmTrap::OutOfBoundsArray,
    WasmTrap::ArrayTooLarge,
    WasmTrap::Exception,
    WasmTrap::Unsupported,
    WasmTrap::Terminated,
];

impl From<u64> for WasmTrap {
    fn from(code: u64) -> Self {
        TRAPS.into_iter().find(|&t| t as u64 == code).unwrap_or(WasmTrap::Unsupported)
    }
}

/// The callbacks and the entry into machine code.
pub struct WasmJit;

impl WasmJit {
    native! {
        /// Stops for what `WasmCtx::STOP` asks.
        fn poll<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>) -> u64 {
            let ctx = unsafe { &mut *ctx };
            let r = unsafe { ctx.store() }.poll();
            ctx.refresh();
            ctx.status(r)
        }
    }

    native! {
        /// Runs instruction `pc` of `code` over the registers at `regs`.
        fn step<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>, pc: u64, regs: *mut u64, code: *const Code) -> u64 {
            let ctx = unsafe { &mut *ctx };
            let store = unsafe { ctx.store() };
            let code = unsafe {
                Arc::increment_strong_count(code);
                Arc::from_raw(code)
            };
            let n = code.registers as usize;
            let fp = store.stack.len();
            let regs = unsafe { core::slice::from_raw_parts_mut(regs, n) };
            store.stack.extend_from_slice(regs);
            let act = Activation { instance: unsafe { ctx.instance() }, code, fp, pc: usize::try_from(pc).unwrap_or(usize::MAX) };
            let r = store.step(act);
            regs.copy_from_slice(&store.stack[fp..fp + n]);
            store.truncate(fp);
            ctx.refresh();
            ctx.status(r)
        }
    }

    native! {
        /// Calls function `index` with the argument words at `args`; the result words replace them.
        fn call<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>, index: u64, args: *mut u64) -> u64 {
            let ctx = unsafe { &mut *ctx };
            let callee = unsafe { ctx.instance() }.func(usize::try_from(index).unwrap_or(usize::MAX));
            unsafe { Self::invoke(ctx, callee, args) }
        }
    }

    native! {
        /// Reads (`set == 0`) global `index` into the registers at `regs`, or writes it from them.
        fn global<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>, index: u64, regs: *mut u64, set: u64) -> u64 {
            let ctx = unsafe { &mut *ctx };
            let g = unsafe { ctx.instance() }.global(usize::try_from(index).unwrap_or(usize::MAX));
            let wide = g.ty.content == j8bytecode::WasmValType::V128;
            let words = unsafe { core::slice::from_raw_parts_mut(regs, if wide { 2 } else { 1 }) };
            if set == 0 {
                let (s, v) = g.get();
                words[0] = if wide { u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0) } else { s };
                if wide {
                    words[1] = u64::try_from(v >> u64::BITS).unwrap_or(0);
                }
            } else {
                let v = if wide { (u128::from(words[1]) << u64::BITS) | u128::from(words[0]) } else { 0 };
                g.set(unsafe { ctx.store() }.mc, (words[0], v));
            }
            0
        }
    }

    native! {
        /// `call.ind`: `packed` is the table above the type, `at` the index.
        fn indirect<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>, packed: u64, at: u64, args: *mut u64) -> u64 {
            let ctx = unsafe { &mut *ctx };
            let instance = unsafe { ctx.instance() };
            let (table, ty) = (packed >> u32::BITS, packed & u64::from(u32::MAX));
            let t = instance.table(usize::try_from(table).unwrap_or(usize::MAX));
            let i = t.index(at);
            let store = unsafe { ctx.store() };
            let callee = t
                .cells()
                .get(usize::try_from(i).unwrap_or(usize::MAX))
                .ok_or(WasmTrap::UndefinedElement)
                .and_then(|e| store.callee(instance, u32::try_from(ty).unwrap_or(u32::MAX), e.get()));
            match callee {
                Ok(c) => unsafe { Self::invoke(ctx, c, args) },
                Err(e) => ctx.status(Err(e)),
            }
        }
    }

    native! {
        /// `call.ref` with reference `r`.
        fn call_ref<'a, 'scope>(ctx: *mut WasmCtx<'a, 'scope>, _unused: u64, r: u64, args: *mut u64) -> u64 {
            let ctx = unsafe { &mut *ctx };
            match Ptr::get::<WasmFunc<'scope>>(r) {
                Some(c) => unsafe { Self::invoke(ctx, c, args) },
                None => ctx.status(Err(WasmTrap::NullReference)),
            }
        }
    }

    /// # Safety
    /// `args` holds `callee`'s parameter words and room for its result words.
    unsafe fn invoke<'scope>(ctx: &mut WasmCtx<'_, 'scope>, callee: &'scope WasmFunc<'scope>, args: *mut u64) -> u64 {
        let store = unsafe { ctx.store() };
        let caller = ctx.instance;
        if let Some(inst) = callee.instance.get() {
            let instance = inst.get();
            let code = instance.module.code(callee.index);
            if let Some(m) = Self::jitted(store, &code) {
                ctx.enter(instance);
                let status = unsafe { enter(m.call, core::ptr::from_mut(ctx), args, usize::from(code.code.params)) };
                ctx.instance = caller;
                ctx.refresh();
                return status;
            }
        }
        let ty = store.func_type(callee);
        let (params, results) = (WasmStore::words(&ty.params), WasmStore::words(&ty.results));
        let fp = store.stack.len();
        store.stack.extend_from_slice(unsafe { core::slice::from_raw_parts(args, params) });
        store.reserve(fp + results);
        let r = store.enter(callee, fp);
        if r.is_ok() {
            unsafe { core::slice::from_raw_parts_mut(args, results) }.copy_from_slice(&store.stack[fp..fp + results]);
        }
        store.truncate(fp);
        ctx.refresh();
        ctx.status(r)
    }

    /// `code`'s machine code, compiling it once it is hot from calls.
    pub fn jitted(store: &WasmStore<'_, '_>, code: &Arc<Code>) -> Option<WasmMachine> {
        Self::hot(store, code, &code.calls)
    }

    /// `code`'s machine code, compiling it once it is hot from loops.
    fn looped(store: &WasmStore<'_, '_>, code: &Arc<Code>) -> Option<WasmMachine> {
        Self::hot(store, code, &code.loops)
    }

    fn hot(store: &WasmStore<'_, '_>, code: &Arc<Code>, counter: &AtomicU32) -> Option<WasmMachine> {
        let tier = store.tier?;
        if !code.handlers.is_empty() || store.ctx.deep() {
            return None;
        }
        if let Some(&m) = code.machine.get() {
            return (m.call != 0).then_some(m);
        }
        if counter.fetch_add(1, Ordering::Relaxed) < tier.threshold() || code.asked.swap(true, Ordering::Relaxed) {
            return None;
        }
        let f = WasmJitFunction {
            code: &code.code,
            owner: Arc::clone(code) as Arc<dyn core::any::Any + Send + Sync>,
            params: u32::from(code.code.params),
            results: code.outputs,
            registers: code.registers,
            memory64: code.memory64,
            imports: code.imports,
            entries: code.entries,
            globals: &code.globals,
            this: Arc::as_ptr(code) as usize as u64,
            step: Self::step as *const () as usize as u64,
            call: Self::call as *const () as usize as u64,
            global: Self::global as *const () as usize as u64,
            indirect: Self::indirect as *const () as usize as u64,
            call_ref: Self::call_ref as *const () as usize as u64,
            poll: Self::poll as *const () as usize as u64,
        };
        let m = match tier.wasm(&f) {
            Compiled::Ready(m) => m,
            Compiled::Later => {
                code.asked.store(false, Ordering::Relaxed);
                return None;
            }
            Compiled::Coming => return code.machine.get().copied().filter(|m| m.call != 0),
            Compiled::Never => WasmMachine::default(),
        };
        // Another isolate may have been first: the module is shared.
        let m = *code.machine.get_or_init(|| m);
        if let Some(cell) = code.entry() {
            cell.store(m.call, Ordering::Release);
        }
        (m.call != 0).then_some(m)
    }

    /// Runs `code`'s machine code `entry` as a call: the parameters are at `fp`, the results go there.
    pub fn machine<'scope>(store: &mut WasmStore<'_, 'scope>, entry: u64, instance: &'scope WasmInstance<'scope>, code: &Code, fp: usize) -> Result<(), WasmTrap> {
        let (params, results) = (usize::from(code.code.params), code.outputs as usize);
        store.reserve(fp + results);
        Self::run(store, entry, instance, fp, [params, results])
    }

    /// At a loop's back edge in the frame on top: continues it in machine code when the function is hot.
    pub fn osr<'scope>(store: &mut WasmStore<'_, 'scope>, frames: &mut Vec<Activation<'scope>>) -> Result<(), WasmTrap> {
        let Some(f) = frames.last() else { return Ok(()) };
        let Some(m) = Self::looped(store, &f.code) else { return Ok(()) };
        let (instance, fp, n, results) = (f.instance, f.fp, f.code.registers as usize, f.code.outputs as usize);
        store.ctx.osr = u64::try_from(f.pc).unwrap_or(u64::MAX);
        store.reserve(fp + results);
        Self::run(store, m.osr, instance, fp, [n, results])?;
        frames.pop();
        Ok(())
    }

    fn run<'scope>(store: &mut WasmStore<'_, 'scope>, entry: u64, instance: &'scope WasmInstance<'scope>, fp: usize, [inputs, outputs]: [usize; 2]) -> Result<(), WasmTrap> {
        let width = inputs.max(outputs);
        let mut inline = [0u64; WasmCtx::INLINE_IO];
        let mut heap = Vec::new();
        let io: &mut [u64] = if width <= WasmCtx::INLINE_IO {
            &mut inline[..width]
        } else {
            heap.resize(width, 0);
            &mut heap
        };
        io[..inputs].copy_from_slice(&store.stack[fp..fp + inputs]);
        let caller = store.ctx.instance;
        let this = core::ptr::from_mut(store);
        store.ctx.store = this;
        store.ctx.status = WasmCtx::RETURNED;
        store.ctx.enter(instance);
        let outer = store.ctx.limit == 0;
        if outer {
            store.ctx.limit = here().saturating_sub(WasmCtx::DEPTH);
        }
        let status = unsafe { enter(entry, core::ptr::from_mut(&mut *store.ctx), io.as_mut_ptr(), inputs) };
        if outer {
            store.ctx.limit = 0;
        }
        store.ctx.instance = caller;
        store.ctx.refresh();
        match status {
            WasmCtx::RETURNED => {
                store.stack[fp..fp + outputs].copy_from_slice(&io[..outputs]);
                Ok(())
            }
            WasmCtx::THREW => Err(WasmTrap::Exception),
            _ => Err(WasmTrap::from(store.ctx.trap)),
        }
    }
}

impl<'a, 'scope> WasmStore<'a, 'scope> {
    /// Runs hot functions through `tier`'s machine code.
    #[must_use]
    pub fn with_tier(mut self, tier: &'a dyn Tier) -> Self {
        self.tier = Some(tier);
        self
    }

    /// Boxed: machine code keeps its address while the store moves.
    #[expect(clippy::unnecessary_box_returns, reason = "the context needs a stable address")]
    pub(super) fn new_ctx() -> alloc::boxed::Box<WasmCtx<'a, 'scope>> {
        alloc::boxed::Box::new(WasmCtx::new())
    }
}
