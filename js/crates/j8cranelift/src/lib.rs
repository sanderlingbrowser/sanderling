//! The machine-code tier of WebAssembly and JavaScript, by Cranelift.
//!
//! A function that is hot goes to a thread that compiles it, while the interpreter goes on with it, and has its machine
//! code from then on. That code never has to be given up: the types of WebAssembly are known, and that of JavaScript tests
//! them where it goes.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use cranelift_codegen::ir::Function;
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa, TargetFrontendConfig};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{Context, control::ControlPlane};
use cranelift_frontend::FunctionBuilderContext;
use j8framework::ScriptText;
use j8executor::{Compiled, Entry, Launcher, Machine, MachineJob, Shelf, Site, Tier, Tiered, WasmJitFunction, WasmMachine, WasmMemoryOwner};

mod blocks;
mod executable;
mod facts;
mod kept;
mod objects;
mod script;
mod simd;
mod sink;
mod tidy;
mod translate;
mod whole;
mod window;

use executable::Executable;
pub use kept::{give, keep, save, take_later};
use kept::Kept;
use translate::{Kind, Translator};

/// Compiles functions after `threshold` calls or turns of a loop.
pub struct Cranelift {
    threshold: u32,
    patience: u32,
    /// Whether the caller waits for the machine code.
    waits: bool,
    /// Whether what it compiles can wait for that of others.
    behind: bool,
}

impl Default for Cranelift {
    fn default() -> Self {
        // A page whose scripts run for a moment only is done before the compiler helps, and while it works the scripts are slower. With 30, pages that make
        // thousands of elements in one go took a tenth longer.
        // Sanderling: lower initial compile threshold (200 -> 100) and patience (150 -> 40 -> 16) so
        // warm-up Closure helpers also JIT on Pass 1 and persist into Pass 2.
        Self { threshold: 100, patience: 16, waits: false, behind: false }
    }
}

impl Cranelift {
    /// For a thread that nobody waits for at once, as a page's workers: the functions of others are compiled before its own.
    #[must_use]
    pub fn behind(self) -> Self {
        Self { behind: true, ..self }
    }

    /// Compiles every function before its first call, for tests.
    pub fn eager() -> Self {
        Self::after(0)
    }

    /// Compiles every function after `threshold` calls or turns of a loop and waits for it, for tests: what the instructions found
    /// before that decides about the code.
    pub fn after(threshold: u32) -> Self {
        if std::env::var_os("J8_OPT").is_some_and(|v| v == "0") {
            j8executor::set_trusts(false);
        }
        Self { threshold, patience: 0, waits: true, behind: false }
    }
}

impl Tier for Cranelift {
    fn threshold(&self) -> u32 {
        self.threshold
    }

    fn patience(&self) -> u32 {
        self.patience
    }

    fn enter(&self, _: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        Tiered::Interpret
    }

    fn osr(&self, _: &mut Entry<'_, '_, '_, '_, '_>, _: usize) -> Tiered {
        Tiered::Interpret
    }

    fn wasm(&self, f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        let Some(isa) = isa(false) else { return Compiled::Never };
        if !self.waits {
            let f = f.owned();
            let job = Box::new(move |c: &mut Compiler, batch: &mut Batch| match c.compile(isa, &f) {
                Some(codes) => batch.add(codes, move |at, memory| f.install(Some(wasm_machine(at, memory)))),
                None => f.install(None),
            });
            return if Workers::take(Waiting::new(0, 0, job)) { Compiled::Coming } else { Compiled::Never };
        }
        let made = Compiler::default().compile(isa, f).and_then(|codes| {
            let sizes = [codes[0].len(), codes[1].len()];
            let memory = Executable::new(&codes.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
            Some(wasm_machine(places(memory.base(), sizes), Arc::new(memory)))
        });
        if made.is_none() && std::env::var_os("J8_WASM_REFUSED").is_some() {
            std::eprintln!("wasm: no machine code for a function of {} instructions", f.code.insns.len());
        }
        f.install(made);
        Compiled::Coming
    }

    fn shelf(&self, address: &str, text: &ScriptText) -> Option<Arc<dyn Shelf>> {
        kept::shelf(address, text).map(|s| s as Arc<dyn Shelf>)
    }

    fn script(&self, job: MachineJob) -> bool {
        // Compiling takes memory for each instruction. What is longer is mostly the outermost code of a whole library.
        // Sanderling: allow up to 16_000 instructions for linear-time Tier-1 Fastalloc (`!job.again`),
        // while keeping 8_000 for backtracking Tier-2 Ion (`job.again`).
        const LONGEST_FAST: usize = 16_000;
        const LONGEST_OPT: usize = 8000;
        let longest = if job.again { LONGEST_OPT } else { LONGEST_FAST };
        if job.source.code.insns.len() > longest {
            return false;
        }
        // Sanderling: Use single-pass fastalloc for Tier-1 JS (`!job.again`) to cut JIT compile CPU,
        // and backtracking Ion for Tier-2 JS (`job.again`) so hot functions get optimal codegen.
        let Some(isa) = isa_for(if job.again { IsaKind::ScriptOpt } else { IsaKind::ScriptFast }) else { return false };
        /// What matters less counts as so many times as much work: that of a thread nobody waits for, and better code for what has some.
        const LATER: usize = 4;
        let key = job.key();
        let insns = job.source.code.insns.len() + job.callees.iter().map(|c| c.source.code.insns.len()).sum::<usize>();
        let work = insns * if self.behind { LATER } else { 1 } * if job.again { LATER } else { 1 };
        let opted = job.again;
        let job: Job = Box::new(move |c: &mut Compiler, batch: &mut Batch| match job.is_wanted().then(|| c.script(isa, &job)).flatten() {
            Some((code, entries)) => {
                let size = code.len();
                batch.add([code, Vec::new()], move |at, memory| {
                    if let Some(shelf) = job.shelf.clone().and_then(|s| s.as_any().downcast::<Kept>().ok()) {
                        shelf.keep(&job.source, &entries, job.sites, &script::merged(&job), &memory, at[0] - memory.base(), size, opted);
                    }
                    let sites = script::merged(&job).iter().map(|m| Site::new(m.called.pc, Arc::clone(&m.called.source.code), m.up)).collect();
                    // SAFETY: the code is a function of that kind, and `Script` keeps to the rules.
                    job.install(launcher().and_then(|launcher| unsafe { Machine::new(launcher, at[0], &entries, sites, Box::new(memory)) }).map(|m| m.with_opted(opted)));
                });
            }
            None => job.install(None),
        });
        if self.waits {
            let mut batch = Batch::default();
            job(&mut Compiler::default(), &mut batch);
            batch.publish();
            return true;
        }
        let accepted = Workers::take(Waiting::new(key, work, job));
        if accepted {
            // The stubs that all machine code is entered with are made beside the first function.
            // Where no thread is free for it, they are made when they are needed.
            static PREPARE: std::sync::Once = std::sync::Once::new();
            PREPARE.call_once(|| {
                if Workers::limit() > 1 && LAUNCHER.get().is_none() {
                    Workers::take(Waiting::new(0, usize::MAX, Box::new(|_, _| {
                        let _ = launcher();
                    })));
                }
            });
        }
        accepted
    }

    fn hurry(&self, key: usize) {
        if let Some(job) = Workers::get().jobs.iter_mut().find(|job| job.key == key) {
            job.work /= 4;
        }
    }
}

/// The entries of a function of WebAssembly at these addresses.
fn wasm_machine(at: [usize; 2], memory: Arc<Executable>) -> (WasmMachine, WasmMemoryOwner) {
    (WasmMachine { call: at[0] as u64, osr: at[1] as u64 }, Box::new(memory))
}

/// Where two pieces of code of one function are, when the first is at `base`; that of an empty second one is the first's.
fn places(base: usize, sizes: [usize; 2]) -> [usize; 2] {
    [base, if sizes[1] == 0 { base } else { base + sizes[0].next_multiple_of(Executable::ALIGN) }]
}

type Job = Box<dyn FnOnce(&mut Compiler, &mut Batch) + Send>;

/// Gives a function its code, of which this is where it is.
type Install = Box<dyn FnOnce([usize; 2], Arc<Executable>)>;

/// Compiled functions that are to share memory, which comes in whole pages.
#[derive(Default)]
struct Batch {
    waiting: Vec<([Vec<u8>; 2], Install)>,
    size: usize,
}

impl Batch {
    /// Functions wait for others only up to here.
    const FULL: usize = 64 << 10;

    /// Sanderling: publish Tier-1 batches within 2 ms (down from 5 ms) to reduce JIT latency.
    const SOON: Duration = Duration::from_millis(2);

    fn add(&mut self, codes: [Vec<u8>; 2], install: impl FnOnce([usize; 2], Arc<Executable>) + 'static) {
        self.size += codes.iter().map(|c| c.len().next_multiple_of(Executable::ALIGN)).sum::<usize>();
        self.waiting.push((codes, Box::new(install)));
    }

    /// Makes the functions that wait ready to run.
    fn publish(&mut self) {
        self.size = 0;
        let waiting = core::mem::take(&mut self.waiting);
        let codes: Vec<&[u8]> = waiting.iter().flat_map(|(codes, _)| codes.iter().map(Vec::as_slice)).collect();
        // Without memory the functions stay with the interpreter.
        let Some(memory) = Executable::new(&codes).map(Arc::new) else { return };
        let mut at = memory.base();
        for (codes, install) in waiting {
            let sizes = [codes[0].len(), codes[1].len()];
            install(places(at, sizes), Arc::clone(&memory));
            at += sizes.iter().map(|n| n.next_multiple_of(Executable::ALIGN)).sum::<usize>();
        }
    }
}

/// A function that is to be compiled.
struct Waiting {
    /// See [`MachineJob::key`], or 0.
    key: usize,
    /// How much there is to do, in instructions, and the more the less it matters that it is done soon.
    work: usize,
    since: Instant,
    job: Job,
}

impl Waiting {
    fn new(key: usize, work: usize, job: Job) -> Self {
        Self { key, work, since: Instant::now(), job }
    }

    /// The least of all is the next one. A page that loads has hundreds of functions here: what is short goes first, so that few wait for long ones, and
    /// what has waited long goes before what has not, so that nothing waits for ever.
    fn rank(&self, now: Instant) -> i64 {
        /// So many milliseconds of waiting count for an instruction less.
        const EACH: i64 = 32;
        let waited = i64::try_from(now.duration_since(self.since).as_millis()).unwrap_or(i64::MAX);
        i64::try_from(self.work).unwrap_or(i64::MAX).saturating_sub(waited / EACH)
    }
}

/// The threads that compile, for the whole process. They end when there was nothing to do for a while: Cranelift leaves them with
/// megabytes that the allocator keeps for a thread as long as it is there.
#[derive(Default)]
struct Workers {
    jobs: Vec<Waiting>,
    threads: usize,
    /// Those without a job.
    idle: usize,
}

static WORKERS: Mutex<Workers> = Mutex::new(Workers { jobs: Vec::new(), threads: 0, idle: 0 });

/// There are more jobs.
static MORE: Condvar = Condvar::new();

impl Workers {
    const MOST: usize = 8;

    /// How long a thread waits for a job.
    const STAY: Duration = Duration::from_millis(500);

    fn get() -> MutexGuard<'static, Self> {
        WORKERS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The most threads there may be.
    fn limit() -> usize {
        // Asking takes about 10 microseconds on Linux, which reads files for it, and scripts wait
        static THREADS: OnceLock<usize> = OnceLock::new();
        *THREADS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, Self::MOST)))
    }

    /// Takes a job on, unless there are no threads.
    fn take(job: Waiting) -> bool {
        let mut workers = Self::get();
        workers.jobs.push(job);
        if workers.jobs.len() <= workers.idle {
            MORE.notify_one();
            return true;
        }
        if workers.threads < Self::limit() && std::thread::Builder::new().name(String::from("Machine code")).spawn(Self::serve).is_ok() {
            workers.threads += 1;
        }
        if workers.threads == 0 {
            workers.jobs.clear();
        }
        workers.threads > 0
    }

    /// The job to do first. Of those that are as good it is the oldest.
    fn first(&mut self) -> Option<Job> {
        let now = Instant::now();
        let (i, _) = self.jobs.iter().enumerate().min_by_key(|(_, job)| job.rank(now))?;
        Some(self.jobs.remove(i).job)
    }

    /// The next job, if one comes soon. Without, the thread is no longer counted.
    fn next() -> Option<Job> {
        let mut workers = Self::get();
        workers.idle += 1;
        let (mut workers, _) = MORE.wait_timeout_while(workers, Self::STAY, |w| w.jobs.is_empty()).unwrap_or_else(PoisonError::into_inner);
        workers.idle -= 1;
        let job = workers.first();
        if job.is_none() {
            workers.threads -= 1;
        }
        job
    }

    fn serve() {
        let mut compiler = Compiler::default();
        let mut batch = Batch::default();
        let mut began = Instant::now();
        loop {
            let job = if batch.waiting.is_empty() {
                let Some(job) = Self::next() else { return kept::save() };
                began = Instant::now();
                job
            } else {
                let next = if batch.size < Batch::FULL && began.elapsed() < Batch::SOON { Self::get().first() } else { None };
                let Some(job) = next else {
                    batch.publish();
                    continue;
                };
                job
            };
            // A function that Cranelift fails on stays with the interpreter.
            if std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| job(&mut compiler, &mut batch))).is_err() {
                compiler = Compiler::default();
            }
        }
    }
}

/// Sanderling: Cranelift target ISA profiles. Tier-1 JS uses `single_pass` (Fastalloc)
/// while Tier-2 JS, launcher stubs, and Wasm keep `backtracking` (Ion).
#[derive(Clone, Copy)]
enum IsaKind {
    Wasm = 0,
    ScriptOpt = 1,
    ScriptFast = 2,
}

/// Code for this machine, or none if Cranelift has none for it: of WebAssembly, or of JavaScript (`script`).
fn isa(script: bool) -> Option<&'static OwnedTargetIsa> {
    isa_for(if script { IsaKind::ScriptOpt } else { IsaKind::Wasm })
}

/// Sanderling: Dual-ISA target lookup. `ScriptFast` and `ScriptOpt` share identical ABI,
/// calling convention, frame pointers, pinned register, probestack, and CPU ISA flags;
/// only `regalloc_algorithm` differs (`single_pass` vs `backtracking`).
fn isa_for(kind: IsaKind) -> Option<&'static OwnedTargetIsa> {
    static ISAS: [OnceLock<Option<OwnedTargetIsa>>; 3] = [const { OnceLock::new() }; 3];
    let script = !matches!(kind, IsaKind::Wasm);
    // The code of scripts is as fast without the optimizer, which takes a third of the time: `Script` knows better what need not be done twice.
    let level = if script { "none" } else { "speed" };
    let regalloc = match kind {
        IsaKind::ScriptFast => "single_pass",
        IsaKind::Wasm | IsaKind::ScriptOpt => "backtracking",
    };
    ISAS[kind as usize]
        .get_or_init(|| {
            let mut flags = settings::builder();
            for (name, value) in [
                ("opt_level", level),
                ("regalloc_algorithm", regalloc),
                ("enable_verifier", if cfg!(debug_assertions) { "true" } else { "false" }),
                // Windows gives a thread its stack page by page.
                ("enable_probestack", "true"),
                ("probestack_strategy", "inline"),
                ("unwind_info", "false"),
                // A tail call needs it.
                ("preserve_frame_pointers", if script { "true" } else { "false" }),
                // It holds the address of the registers of the function that runs.
                ("enable_pinned_reg", if script { "true" } else { "false" }),
            ] {
                flags.set(name, value).ok()?;
            }
            cranelift_native::builder().ok()?.finish(settings::Flags::new(flags)).ok()
        })
        .as_ref()
}

static LAUNCHER: OnceLock<Option<(Launcher, Executable)>> = OnceLock::new();

/// The functions that the machine code of scripts is entered with and calls others through.
fn launcher() -> Option<&'static Launcher> {
    launcher_code().map(|(launcher, _)| launcher)
}

/// It with its machine code.
fn launcher_code() -> Option<&'static (Launcher, Executable)> {
    let made = LAUNCHER.get_or_init(|| {
        let isa = isa(true)?;
        // Sanderling: Reuse a single Context and FunctionBuilderContext across all launcher stubs.
        let mut context = Context::new();
        let mut frontend = FunctionBuilderContext::new();
        let mut make = |build: fn(&mut Function, &mut FunctionBuilderContext, CallConv, TargetFrontendConfig)| {
            context.clear();
            build(&mut context.func, &mut frontend, convention(isa), isa.frontend_config());
            Compiler::finish(isa, &mut context)
        };
        let codes = [make(script::launch)?, make(script::careful)?, make(script::call)?, make(script::construct)?, make(script::getter)?, make(script::direct)?, make(script::direct_far)?, make(script::append)?, make(script::reach)?];
        let memory = Executable::new(&codes.each_ref().map(|c| &c[..]))?;
        let mut at = memory.base();
        let places = codes.map(|c| {
            let place = at;
            at += c.len().next_multiple_of(Executable::ALIGN);
            place
        });
        // SAFETY: they are what they are to be, and the memory stays with them.
        Some((unsafe { Launcher::new(places) }, memory))
    });
    made.as_ref()
}

/// The calling convention of the executor's callbacks and entries.
fn convention(isa: &OwnedTargetIsa) -> CallConv {
    if cfg!(target_arch = "x86_64") { CallConv::SystemV } else { isa.default_call_conv() }
}

struct Compiler {
    frontend: FunctionBuilderContext,
    /// Sanderling: Reused across compilations on this worker thread via `Context::clear()`
    /// to avoid reallocating Cranelift's IR, CFG, dominator tree, loop analysis, and
    /// `regalloc2::Ctx` arenas for every function.
    context: Context,
}

impl Default for Compiler {
    fn default() -> Self {
        Self { frontend: FunctionBuilderContext::new(), context: Context::new() }
    }
}

impl Compiler {
    /// Sanderling: Reset reused compilation buffers after unusually large functions so a single
    /// outlier compilation does not pin tens of MiB on a worker thread.
    const MAX_RETAINED_CODE: usize = 256 << 10;
    const MAX_RETAINED_INSTS: usize = 32_768;

    fn trim_context(&mut self, code_len: usize) {
        if code_len > Self::MAX_RETAINED_CODE || self.context.func.dfg.num_insts() > Self::MAX_RETAINED_INSTS {
            self.context = Context::new();
            self.frontend = FunctionBuilderContext::new();
        }
    }

    /// The machine code of `f` for calls, and that for entering its loops.
    fn compile(&mut self, isa: &OwnedTargetIsa, f: &WasmJitFunction<'_>) -> Option<[Vec<u8>; 2]> {
        let blocks = blocks::Blocks::new(f)?;
        let call = self.code(isa, f, &blocks, Kind::Call)?;
        let osr = if blocks.loops.is_empty() { Vec::new() } else { self.code(isa, f, &blocks, Kind::Osr)? };
        Some([call, osr])
    }

    fn code(&mut self, isa: &OwnedTargetIsa, f: &WasmJitFunction<'_>, blocks: &blocks::Blocks, kind: Kind) -> Option<Vec<u8>> {
        // Sanderling: Reuse the worker's Cranelift `Context` across compilations.
        self.context.clear();
        self.context.func.signature = translate::entry(convention(isa));
        let made = Translator::new(&mut self.context.func, &mut self.frontend, f, blocks, isa.frontend_config()).run(kind);
        if made.is_none() {
            // It was left in the middle of a function.
            self.frontend = FunctionBuilderContext::new();
            self.trim_context(0);
            return None;
        }
        let code = Self::finish(isa, &mut self.context);
        self.trim_context(code.as_ref().map_or(0, Vec::len));
        code
    }

    /// The machine code of a function of JavaScript, and the instructions it can be entered at.
    fn script(&mut self, isa: &OwnedTargetIsa, job: &MachineJob) -> Option<(Vec<u8>, Box<[u32]>)> {
        // Sanderling: Reuse the worker's Cranelift `Context` across compilations.
        self.context.clear();
        let entries = script::Script::new(&mut self.context.func, &mut self.frontend, job, convention(isa), isa.frontend_config()).and_then(script::Script::run);
        let Some((entries, marks)) = entries else {
            // It may have been left in the middle of a function.
            self.frontend = FunctionBuilderContext::new();
            self.trim_context(0);
            return None;
        };
        tidy::shorten(&mut self.context.func);
        let counts = window::carry(&mut self.context.func, &marks.counts, &marks.reads);
        sink::sink(&mut self.context.func, &marks);
        whole::whole(&mut self.context.func, counts);
        tidy::tidy(&mut self.context.func);
        tidy::unload(&mut self.context.func);
        let code = Self::finish(isa, &mut self.context);
        self.trim_context(code.as_ref().map_or(0, Vec::len));
        Some((code?, entries))
    }

    fn finish(isa: &OwnedTargetIsa, context: &mut Context) -> Option<Vec<u8>> {
        #[cfg(debug_assertions)]
        if let Err(errors) = cranelift_codegen::verify_function(&context.func, &**isa) {
            panic!("{errors}");
        }
        let code = context.compile(&**isa, &mut ControlPlane::default()).ok()?;
        // All addresses are constants: a relocation would be for a helper that this machine needs and we do not have.
        let bytes = code.buffer.relocs().is_empty().then(|| code.code_buffer().to_vec());
        // Sanderling: Release `CompiledCode` immediately so a reused `Context` does not retain
        // the emitted code buffer across jobs or while the worker thread is idle.
        let _ = context.take_compiled_code();
        bytes
    }
}

