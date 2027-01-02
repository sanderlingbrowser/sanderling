//! The machine-code tier of WebAssembly and JavaScript, by Cranelift.
//!
//! A function that is hot goes to a thread that compiles it, while the interpreter goes on with it, and has its machine
//! code from then on. That code never has to be given up: the types of WebAssembly are known, and that of JavaScript tests
//! them where it goes.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::VecDeque;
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
mod stats;
mod sink;
mod tidy;
mod translate;
mod whole;
mod window;

use executable::Executable;
pub use kept::{Gift, Lasting, from_a_file, give, keep, never_keep, save, take_later, target};
pub use stats::report;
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
        stats::begin();
        // A page whose scripts run for a moment only is done before the compiler helps, and while it works the scripts are slower. With 30, pages that make
        // thousands of elements in one go took a tenth longer. A page as large as YouTube's has some thousand functions that are hot once and never again: with a
        // patience of 1000, its threads made machine code for as long as its scripts ran, and it took longer to show its videos than without any.
        Self { threshold: 400, patience: 4000, waits: false, behind: false }
    }
}

impl Cranelift {
    /// Compiling takes memory for each instruction. What is longer is mostly the outermost code of a whole library.
    const LONGEST: usize = 8000;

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
            let job = Box::new(move |c: &mut Compiler, batch: &mut Batch| match timed(&stats::WASM_CPU_NS, || c.compile(isa, &f)).0 {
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

    fn own_shelf(&self) -> Option<Arc<dyn Shelf>> {
        Some(kept::own_shelf())
    }

    fn script(&self, job: MachineJob) -> bool {
        if job.source.code.insns.len() > Self::LONGEST {
            return false;
        }
        let Some(isa) = isa(true) else { return false };
        /// What matters less counts as so many times as much work: that of a thread nobody waits for, and better code for what has some.
        const LATER: usize = 4;
        let key = job.key();
        let insns = job.source.code.insns.len() + job.callees.iter().map(|c| c.source.code.insns.len()).sum::<usize>();
        let work = insns * if self.behind { LATER } else { 1 } * if job.again { LATER } else { 1 };
        let better = job.again;
        let job: Job = Box::new(move |c: &mut Compiler, batch: &mut Batch| {
            let wanted = job.is_wanted();
            let started = Instant::now();
            let (made, time) = if wanted { timed(&stats::COMPILE_CPU_NS, || c.script(isa, &job)) } else { (None, Duration::ZERO) };
            if wanted {
                ASKED_NS.fetch_add(stats::nanos(time), Ordering::Relaxed);
                stats::time(&stats::COMPILE_WALL_NS, started);
                stats::add(if made.is_some() { &stats::COMPILED } else { &stats::COMPILE_FAILED }, 1);
                if job.shelf.is_some() {
                    stats::add(&stats::COMPILED_TO_KEEP, 1);
                    stats::add(&stats::COMPILE_KEEP_CPU_NS, stats::nanos(time));
                }
            }
            let cost = u32::try_from(time.as_micros()).unwrap_or(u32::MAX);
            match made {
            Some((code, entries)) => {
                let size = code.len();
                stats::add(&stats::COMPILED_BYTES, size as u64);
                batch.add([code, Vec::new()], move |at, memory| {
                    to_shelf(&job, &entries, (at[0], size), &memory, cost);
                    let sites = script::merged(&job).iter().map(|m| Site::new(m.called.pc, Arc::clone(&m.called.source.code), m.up)).collect();
                    // SAFETY: the code is a function of that kind, and `Script` keeps to the rules.
                    job.install(launcher().and_then(|launcher| unsafe { Machine::new(launcher, at[0], &entries, sites, Box::new(memory)) }).map(|machine| machine.into_better(better).into_local(job.source.guesses())));
                    stats::first(&stats::FIRST_MADE_NS);
                    job.for_later().into_iter().for_each(Workers::take_later);
                });
            }
            // The page was left, but others may come.
            None if !wanted => job.for_later().into_iter().for_each(Workers::take_later),
            None => job.install(None),
            }
        });
        if self.waits {
            let mut batch = Batch::default();
            job(&mut Compiler::default(), &mut batch);
            batch.publish();
            while let Some(job) = { Workers::get().first_later() } {
                job(&mut Compiler::default(), &mut batch);
                batch.publish();
            }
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

    fn script_later(&self, job: MachineJob) {
        if !self.waits {
            Workers::get().asked = Some(Instant::now());
            Workers::take_later(job);
        }
    }

    fn hurry(&self, key: usize) {
        if let Some(job) = Workers::get().jobs.iter_mut().find(|job| job.key == key) {
            job.work /= 4;
        }
    }
}

/// Puts the machine code of `job`, so many bytes from an address in `memory`, where that of its script is kept, if that is so. It took `cost` microseconds.
fn to_shelf(job: &MachineJob, entries: &[u32], (at, size): (usize, usize), memory: &Arc<Executable>, cost: u32) {
    if let Some(shelf) = job.shelf.clone().and_then(|s| s.as_any().downcast::<Kept>().ok()) {
        shelf.keep(&job.source, entries, job.sites, &script::merged(job), memory, at - memory.base(), size, cost, job.again);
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

/// Also gives the processor time that it took, and adds that to `to`.
fn timed<R>(to: &core::sync::atomic::AtomicU64, make: impl FnOnce() -> R) -> (R, Duration) {
    let started = stats::thread_time();
    let made = make();
    let time = stats::thread_time().saturating_sub(started);
    stats::add(to, stats::nanos(time));
    (made, time)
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
    /// What no page waits for: see [`MachineJob::for_later`]. One thread does all of it.
    later: VecDeque<MachineJob>,
    is_later: bool,
    /// When a page last wanted something.
    asked: Option<Instant>,
    threads: usize,
    /// Those without a job.
    idle: usize,
}

static WORKERS: Mutex<Workers> = Mutex::new(Workers { jobs: Vec::new(), later: VecDeque::new(), is_later: false, asked: None, threads: 0, idle: 0 });

/// There are more jobs.
static MORE: Condvar = Condvar::new();

/// The processor time that compiling scripts took, in nanoseconds: what pages asked for, and what was for later.
static ASKED_NS: AtomicU64 = AtomicU64::new(0);
static LATER_NS: AtomicU64 = AtomicU64::new(0);

impl Workers {
    const MOST: usize = 8;

    /// How long a thread waits for a job.
    const STAY: Duration = Duration::from_millis(500);

    /// So long no page wanted anything when what is for later is made. It would hold up the page otherwise, as two processors are often one that does two
    /// things. With many of them some are free.
    fn quiet() -> Duration {
        Duration::from_millis(if Self::limit() < 4 { 150 } else { 20 })
    }

    /// How much of that is left.
    fn rest(&self) -> Duration {
        self.asked.map_or(Duration::ZERO, |asked| Self::quiet().saturating_sub(asked.elapsed()))
    }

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
        workers.asked = Some(Instant::now());
        workers.jobs.push(job);
        stats::most(&stats::QUEUE_MOST, workers.jobs.len() as u64);
        if workers.jobs.len() <= workers.idle {
            MORE.notify_one();
            return true;
        }
        if workers.threads < Self::limit() {
            workers.hire();
        }
        if workers.threads == 0 {
            workers.jobs.clear();
        }
        workers.threads > 0
    }

    /// One more thread.
    fn hire(&mut self) {
        self.threads += usize::from(std::thread::Builder::new().name(String::from("Machine code")).spawn(Self::serve).is_ok());
    }

    /// The job to do first. Of those that are as good it is the oldest.
    fn first(&mut self) -> Option<Job> {
        let now = Instant::now();
        let (i, _) = self.jobs.iter().enumerate().min_by_key(|(_, job)| job.rank(now))?;
        let job = self.jobs.remove(i);
        stats::time(&stats::QUEUE_WAIT_NS, job.since);
        Some(job.job)
    }

    /// The next job, if one comes soon, and whether it is for later. Without, the thread is no longer counted. `is_later` says whether the thread's last one was.
    fn next(is_later: bool) -> Option<(Job, bool)> {
        let mut workers = Self::get();
        workers.is_later &= !is_later;
        let waits = !workers.later.is_empty() && !workers.is_later;
        let mut stay = if waits { workers.rest() } else { Self::STAY };
        workers.idle += 1;
        loop {
            (workers, _) = MORE.wait_timeout_while(workers, stay, |w| w.jobs.is_empty()).unwrap_or_else(PoisonError::into_inner);
            if !workers.jobs.is_empty() || workers.is_later || workers.later.is_empty() {
                break;
            }
            // Nothing else came, but it may have been noted that something is for later.
            stay = workers.rest();
            if stay.is_zero() {
                break;
            }
        }
        workers.idle -= 1;
        if let Some(job) = workers.first() {
            return Some((job, false));
        }
        if !workers.is_later && let Some(job) = workers.first_later() {
            workers.is_later = true;
            return Some((job, true));
        }
        workers.threads -= 1;
        None
    }

    /// Takes on what can wait for all others.
    fn take_later(job: MachineJob) {
        /// A page that left so many behind is not one that most come back to.
        const MOST: usize = 1024;
        // With more instructions it takes so long that a page might have to wait for it after all, most of all for the only thread.
        let longest = if Self::limit() == 1 { 500 } else { 2000 };
        let mut workers = Self::get();
        if workers.later.len() < MOST && job.source.code.insns.len() <= longest && !Self::is_spent() {
            workers.later.push_back(job);
            if workers.threads == 0 {
                workers.hire();
            }
        }
    }

    /// Whether what was made for later took its share of the processor: pages that are not loaded again have nothing of it.
    fn is_spent() -> bool {
        /// So many times what pages asked for themselves.
        const SHARE: u64 = 2;
        LATER_NS.load(Ordering::Relaxed) > SHARE * ASKED_NS.load(Ordering::Relaxed)
    }

    /// The next that is for later, if there is nothing else to do.
    fn first_later(&mut self) -> Option<Job> {
        if Self::is_spent() {
            self.later.clear();
        }
        let job = if self.jobs.is_empty() && self.rest().is_zero() { self.later.pop_front() } else { None }?;
        Some(Box::new(move |c: &mut Compiler, batch: &mut Batch| c.later(job, batch)))
    }

    fn serve() {
        let mut compiler = Compiler::default();
        let mut batch = Batch::default();
        let mut began = Instant::now();
        // What is for later shares no memory with what goes with its page.
        let mut is_later = false;
        loop {
            let job = if batch.waiting.is_empty() {
                let Some((job, later)) = Self::next(is_later) else { return kept::save() };
                (began, is_later) = (Instant::now(), later);
                job
            } else {
                let next = match batch.size < Batch::FULL {
                    true if is_later => Self::get().first_later(),
                    true if began.elapsed() < Batch::SOON => Self::get().first(),
                    _ => None,
                };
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

static LAUNCHER: OnceLock<Option<(Launcher, Executable)>> = OnceLock::new();

/// The functions that the machine code of scripts is entered with and calls others through.
fn launcher() -> Option<&'static Launcher> {
    launcher_code().map(|(launcher, _)| launcher)
}

/// It with its machine code.
fn launcher_code() -> Option<&'static (Launcher, Executable)> {
    let made = LAUNCHER.get_or_init(|| {
        let isa = isa(true)?;
        let make = |build: fn(&mut Function, &mut FunctionBuilderContext, CallConv, TargetFrontendConfig)| {
            let mut context = Context::new();
            build(&mut context.func, &mut FunctionBuilderContext::new(), convention(isa), isa.frontend_config());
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
    // On Windows for ARM that of the system is the usual one of the processor, but Cranelift would take the name of the one for x64.
    if cfg!(any(target_arch = "x86_64", windows)) { CallConv::SystemV } else { isa.default_call_conv() }
}

#[derive(Default)]
struct Compiler {
    frontend: FunctionBuilderContext,
    /// Cleared between script jobs on this worker. Cranelift retains its register-allocation scratch.
    script_context: Option<Box<Context>>,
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
        let mut context = self.script_context.take().unwrap_or_else(|| Box::new(Context::new()));
        let entries = script::Script::new(&mut context.func, &mut self.frontend, job, convention(isa), isa.frontend_config()).and_then(script::Script::run);
        let Some((entries, marks)) = entries else {
            // It may have been left in the middle of a function.
            self.frontend = FunctionBuilderContext::new();
            return None;
        };
        tidy::shorten(&mut context.func);
        let counts = window::carry(&mut context.func, &marks.counts, &marks.reads);
        sink::sink(&mut context.func, &marks);
        whole::whole(&mut context.func, counts);
        tidy::tidy(&mut context.func);
        tidy::unload(&mut context.func);
        let code = Self::finish(isa, &mut context)?;
        // A function large enough to fill a batch shouldn't set the worker's memory use for all the jobs after it.
        if code.len() < Batch::FULL {
            context.clear();
            self.script_context = Some(context);
        }
        Some((code, entries))
    }

    /// As that, only to be kept: see [`MachineJob::for_later`].
    fn later(&mut self, job: MachineJob, batch: &mut Batch) {
        let Some(isa) = isa(true) else { return };
        // The script may have been loaded again meanwhile, or so many others that there is no room for it.
        if !job.shelf.clone().and_then(|shelf| shelf.as_any().downcast::<Kept>().ok()).is_some_and(|shelf| shelf.wants(&job.source)) {
            return;
        }
        let started = Instant::now();
        let (made, time) = timed(&stats::COMPILE_CPU_NS, || self.script(isa, &job));
        LATER_NS.fetch_add(stats::nanos(time), Ordering::Relaxed);
        stats::time(&stats::COMPILE_WALL_NS, started);
        stats::add(&stats::COMPILE_KEEP_CPU_NS, stats::nanos(time));
        stats::add(&stats::COMPILED_TO_KEEP, 1);
        let Some((code, entries)) = made else { return stats::add(&stats::COMPILE_FAILED, 1) };
        stats::add(&stats::COMPILED, 1);
        let cost = u32::try_from(time.as_micros()).unwrap_or(u32::MAX);
        let size = code.len();
        batch.add([code, Vec::new()], move |at, memory| {
            to_shelf(&job, &entries, (at[0], size), &memory, cost);
            kept::forget_first();
        });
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
