//! The machine-code tier of WebAssembly and JavaScript, by Cranelift.
//!
//! A function that is hot goes to a thread that compiles it, while the interpreter goes on with it, and has its machine
//! code from then on. That code never has to be given up: the types of WebAssembly are known, and that of JavaScript tests
//! them where it goes.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use cranelift_codegen::ir::Function;
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa, TargetFrontendConfig};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{Context, control::ControlPlane};
use cranelift_frontend::FunctionBuilderContext;
use j8executor::{Compiled, Entry, Launcher, Machine, MachineJob, Shelf, Site, Tier, Tiered, WasmJitFunction, WasmMachine, WasmMemoryOwner};

mod blocks;
mod executable;
mod facts;
mod kept;
mod script;
mod simd;
mod sink;
mod translate;
mod window;

use executable::Executable;
pub use kept::{keep, save};
use kept::Kept;
use translate::{Kind, Translator};

/// Compiles functions after `threshold` calls or turns of a loop.
pub struct Cranelift {
    threshold: u32,
    patience: u32,
    /// Whether the caller waits for the machine code.
    waits: bool,
}

impl Default for Cranelift {
    fn default() -> Self {
        Self { threshold: 400, patience: 1000, waits: false }
    }
}

impl Cranelift {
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
        Self { threshold, patience: 0, waits: true }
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
            return if Workers::take(0, job) { Compiled::Coming } else { Compiled::Never };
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

    fn shelf(&self, address: &str) -> Option<Arc<dyn Shelf>> {
        kept::shelf(address).map(|s| s as Arc<dyn Shelf>)
    }

    fn script(&self, job: MachineJob) -> bool {
        // Compiling takes memory for each instruction. What is longer is mostly the outermost code of a whole library.
        const LONGEST: usize = 8000;
        if job.source.code.insns.len() > LONGEST {
            return false;
        }
        let Some(isa) = isa(true) else { return false };
        let key = job.key();
        let job: Job = Box::new(move |c: &mut Compiler, batch: &mut Batch| match c.script(isa, &job) {
            Some((code, entries)) => {
                let size = code.len();
                batch.add([code, Vec::new()], move |at, memory| {
                    if let Some(shelf) = job.shelf.clone().and_then(|s| s.as_any().downcast::<Kept>().ok()) {
                        shelf.keep(&job.source.code, &entries, job.sites, &script::merged(&job), &memory, at[0] - memory.base(), size);
                    }
                    let sites = script::merged(&job).iter().map(|m| Site::new(m.called.pc, Arc::clone(&m.called.source.code), &m.caller.code, m.up)).collect();
                    // SAFETY: the code is a function of that kind, and `Script` keeps to the rules.
                    job.install(launcher().and_then(|launcher| unsafe { Machine::new(launcher, at[0], &entries, sites, Box::new(memory)) }));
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
        Workers::take(key, job)
    }

    fn hurry(&self, key: usize) {
        let jobs = &mut Workers::get().jobs;
        if let Some(job) = jobs.iter().position(|&(k, _)| k == key).filter(|&i| i > 0).and_then(|i| jobs.remove(i)) {
            jobs.push_front(job);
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

    /// Or for so long after the first of them was taken on.
    const SOON: Duration = Duration::from_millis(5);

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

/// The threads that compile, for the whole process. They end when there was nothing to do for a while: Cranelift leaves them with
/// megabytes that the allocator keeps for a thread as long as it is there.
#[derive(Default)]
struct Workers {
    /// Each with its [`MachineJob::key`], or 0.
    jobs: VecDeque<(usize, Job)>,
    threads: usize,
    /// Those without a job.
    idle: usize,
}

static WORKERS: Mutex<Workers> = Mutex::new(Workers { jobs: VecDeque::new(), threads: 0, idle: 0 });

/// There are more jobs.
static MORE: Condvar = Condvar::new();

impl Workers {
    const MOST: usize = 4;

    /// How long a thread waits for a job.
    const STAY: Duration = Duration::from_millis(500);

    fn get() -> MutexGuard<'static, Self> {
        WORKERS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a job on, unless there are no threads.
    fn take(key: usize, job: Job) -> bool {
        let mut workers = Self::get();
        workers.jobs.push_back((key, job));
        if workers.jobs.len() <= workers.idle {
            MORE.notify_one();
            return true;
        }
        let most = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, Self::MOST));
        if workers.threads < most && std::thread::Builder::new().name(String::from("Machine code")).spawn(Self::serve).is_ok() {
            workers.threads += 1;
        }
        if workers.threads == 0 {
            workers.jobs.clear();
        }
        workers.threads > 0
    }

    /// The next job, if one comes soon. Without, the thread is no longer counted.
    fn next() -> Option<Job> {
        let mut workers = Self::get();
        workers.idle += 1;
        let (mut workers, _) = MORE.wait_timeout_while(workers, Self::STAY, |w| w.jobs.is_empty()).unwrap_or_else(PoisonError::into_inner);
        workers.idle -= 1;
        let job = workers.jobs.pop_front();
        if job.is_none() {
            workers.threads -= 1;
        }
        job.map(|(_, job)| job)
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
                let next = if batch.size < Batch::FULL && began.elapsed() < Batch::SOON { Self::get().jobs.pop_front().map(|(_, job)| job) } else { None };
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

/// Code for this machine, or none if Cranelift has none for it: of WebAssembly, or of JavaScript (`script`).
fn isa(script: bool) -> Option<&'static OwnedTargetIsa> {
    static ISAS: [OnceLock<Option<OwnedTargetIsa>>; 2] = [const { OnceLock::new() }; 2];
    // The code of scripts is as fast without the optimizer, which takes a third of the time: `Script` knows better what need not be done twice.
    let level = if script { "none" } else { "speed" };
    ISAS[usize::from(script)].get_or_init(|| {
        let mut flags = settings::builder();
        for (name, value) in [
            ("opt_level", level),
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

/// The functions that the machine code of scripts is entered with and calls others through.
fn launcher() -> Option<&'static Launcher> {
    static LAUNCHER: OnceLock<Option<(Launcher, Executable)>> = OnceLock::new();
    let made = LAUNCHER.get_or_init(|| {
        let isa = isa(true)?;
        let make = |build: fn(&mut Function, &mut FunctionBuilderContext, CallConv, TargetFrontendConfig)| {
            let mut context = Context::new();
            build(&mut context.func, &mut FunctionBuilderContext::new(), convention(isa), isa.frontend_config());
            Compiler::finish(isa, &mut context)
        };
        let codes = [make(script::launch)?, make(script::careful)?, make(script::call)?, make(script::construct)?, make(script::getter)?, make(script::direct)?, make(script::direct_far)?, make(script::open_merged)?];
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
    made.as_ref().map(|(launcher, _)| launcher)
}

/// The calling convention of the executor's callbacks and entries.
fn convention(isa: &OwnedTargetIsa) -> CallConv {
    if cfg!(target_arch = "x86_64") { CallConv::SystemV } else { isa.default_call_conv() }
}

#[derive(Default)]
struct Compiler {
    frontend: FunctionBuilderContext,
}

impl Compiler {
    /// The machine code of `f` for calls, and that for entering its loops.
    fn compile(&mut self, isa: &OwnedTargetIsa, f: &WasmJitFunction<'_>) -> Option<[Vec<u8>; 2]> {
        let blocks = blocks::Blocks::new(f)?;
        let call = self.code(isa, f, &blocks, Kind::Call)?;
        let osr = if blocks.loops.is_empty() { Vec::new() } else { self.code(isa, f, &blocks, Kind::Osr)? };
        Some([call, osr])
    }

    fn code(&mut self, isa: &OwnedTargetIsa, f: &WasmJitFunction<'_>, blocks: &blocks::Blocks, kind: Kind) -> Option<Vec<u8>> {
        let mut context = Context::new();
        context.func.signature = translate::entry(convention(isa));
        let made = Translator::new(&mut context.func, &mut self.frontend, f, blocks, isa.frontend_config()).run(kind);
        if made.is_none() {
            // It was left in the middle of a function.
            self.frontend = FunctionBuilderContext::new();
            return None;
        }
        Self::finish(isa, &mut context)
    }

    /// The machine code of a function of JavaScript, and the instructions it can be entered at.
    fn script(&mut self, isa: &OwnedTargetIsa, job: &MachineJob) -> Option<(Vec<u8>, Box<[u32]>)> {
        let mut context = Context::new();
        let entries = script::Script::new(&mut context.func, &mut self.frontend, job, convention(isa), isa.frontend_config()).and_then(script::Script::run);
        let Some((entries, marks)) = entries else {
            // It may have been left in the middle of a function.
            self.frontend = FunctionBuilderContext::new();
            return None;
        };
        window::carry(&mut context.func);
        sink::sink(&mut context.func, &marks);
        Some((Self::finish(isa, &mut context)?, entries))
    }

    fn finish(isa: &OwnedTargetIsa, context: &mut Context) -> Option<Vec<u8>> {
        #[cfg(debug_assertions)]
        if let Err(errors) = cranelift_codegen::verify_function(&context.func, &**isa) {
            panic!("{errors}");
        }
        let code = context.compile(&**isa, &mut ControlPlane::default()).ok()?;
        // All addresses are constants: a relocation would be for a helper that this machine needs and we do not have.
        code.buffer.relocs().is_empty().then(|| code.code_buffer().to_vec())
    }
}

