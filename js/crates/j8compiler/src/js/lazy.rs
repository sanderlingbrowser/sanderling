//! Functions compiled when first called.
//!
//! The first pass checks a whole script and resolves its names, but writes code only for what runs at once. Every
//! other function becomes a [`Stub`]: its place in the text and the scopes around it. The syntax tree is kept in
//! [`Shared`] while the script first runs, when most of the functions it needs are called. After that it goes, being
//! many times as large as the text, and a function called later is parsed again on its own. Everything the resolver
//! found out is keyed by source position, so it holds for the new tree too, once that tree's positions are moved.
//! The trees of the last functions parsed that way stay a while ([`Late`]): the functions in them are often called next, in turns with those of others.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use core::cell::{RefCell, UnsafeCell};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use j8bytecode::{Deferred, Function, Table, Unit};
use j8framework::{Error, ScriptText, Source};
use oxc_allocator::Allocator;
use oxc_ast::ast::{ArrowFunctionBody, ArrowFunctionExpression, BindingIdentifier, Expression, FormalParameters, Function as AstFunction, Program, Statement};
use oxc_ast_visit::{Visit, VisitMut, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;

use super::{Compiler, DebugInfo, Frame, LEVELS_HERE, Level, STACK_BASE, STACK_PER_LEVEL, Tables, arena_for, available_stack_bytes, stack_address};
use crate::class_info::ClassInfo;
use crate::crew;
use crate::eval::EvalCaller;
use crate::flavor::{Body, Flavor, Kind};
use crate::nesting::Nesting;
use crate::scope::{ARGUMENTS, Hidden, Key, NEW_TARGET, THIS};

/// The native stack a first pass may take for functions to be left for later: walking their declarations then takes little on any stack.
pub(super) const SHALLOW: usize = 512 << 10;

/// The native stack a function is compiled in where it is called; one that takes more gets a thread.
const STACK_HERE: usize = LEVELS_HERE * STACK_PER_LEVEL;

/// Sanderling: native stack budget safely usable on the current thread for in-place lazy
/// compilation, keeping at least `STACK_BASE` (1 MiB) headroom on large stacks (e.g. `Script#1`'s
/// 32 MiB stack) while preserving the existing `STACK_HERE` floor on standard smaller threads.
fn stack_budget_here() -> usize {
    available_stack_bytes()
        .saturating_sub(STACK_BASE)
        .max(STACK_HERE)
}

/// The largest tree of a function parsed on its own that stays for the functions inside it, which are often called next.
const KEEP: usize = 2 << 20;

/// What the trees of [`Late`] may take together.
const KEEP_ALL: usize = if cfg!(feature = "forget-trees") { 0 } else { 4 << 20 };

thread_local!(static LATE: RefCell<Late> = const { RefCell::new(Late { trees: VecDeque::new(), bytes: 0 }) });

/// The trees that stay after a function was compiled on this thread, the oldest first.
struct Late {
    trees: VecDeque<(Weak<Shared>, u32, usize)>,
    bytes: usize,
}

impl Late {
    /// Notes tree `id` of `shared`, and lets go of the oldest until the others are not too large. Nobody here may hold the lock on a script's state.
    fn add(shared: &Arc<Shared>, id: u32, bytes: usize) {
        LATE.with_borrow_mut(|late| {
            late.trees.push_back((Arc::downgrade(shared), id, bytes));
            late.bytes += bytes;
            late.shrink(KEEP_ALL);
        });
    }

    fn shrink(&mut self, most: usize) {
        while self.bytes > most
            && let Some((shared, id, bytes)) = self.trees.pop_front()
        {
            self.bytes -= bytes;
            // Another thread may be compiling a function of the script. It then keeps the tree until the script goes, which is seldom.
            if let Some(shared) = shared.upgrade()
                && let Ok(mut state) = shared.state.try_lock()
            {
                state.trees.retain(|t| t.id != id);
            }
        }
    }
}

/// Lets go of the syntax trees that this thread keeps for functions that may be called soon.
pub fn forget_late_trees() {
    LATE.with_borrow_mut(|late| late.shrink(0));
}

/// What the functions of one script share until they are compiled.
pub(super) struct Shared {
    text: ScriptText,
    file: Box<str>,
    /// How deeply the text may nest.
    levels: usize,
    module: bool,
    /// The names that are not in the text as they are.
    names: Names,
    /// Sanderling: count of urgent foreground (`Script#1`) callers waiting to acquire `state`,
    /// checked by `StubPrecompile` background workers so foreground compilation never stalls.
    urgent_waiters: AtomicUsize,
    state: Mutex<State>,
}

/// Sanderling: RAII guard ensuring `Shared::urgent_waiters` is always decremented on lock
/// acquisition or unwind.
struct UrgentGuard<'a>(&'a AtomicUsize);

impl Drop for UrgentGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct Names(Allocator);

// SAFETY: only a compiler of the script allocates in it, and there is one at a time: the first pass, then who holds the lock on `Shared::state`.
unsafe impl Send for Names {}
// SAFETY: as above.
unsafe impl Sync for Names {}

#[derive(Default)]
struct State {
    tables: Tables,
    /// Tree 0 is that of the first pass.
    trees: Vec<Tree>,
    /// How many there were.
    made: u32,
    /// Whether `tables` are.
    settled: bool,
}

struct Tree {
    id: u32,
    alloc: Box<Allocator>,
    /// Those of the parts that were parsed on other threads.
    _parts: Vec<Box<Allocator>>,
    /// The functions in it that wait, as [`Stub::found`] counts them.
    found: Vec<Found<'static>>,
    /// The whole script, where a function could not be parsed on its own.
    whole: Option<&'static Program<'static>>,
}

// SAFETY: the arena has no tie to a thread. The tree in it holds `Cell`s, which are only read, and only by who holds the lock on `Shared::state`.
unsafe impl Send for Tree {}

impl Shared {
    pub fn new(text: ScriptText, file: &str, levels: usize, module: bool) -> Arc<Self> {
        Arc::new(Self {
            text,
            file: file.into(),
            levels,
            module,
            names: Names(Allocator::default()),
            urgent_waiters: AtomicUsize::new(0),
            state: Mutex::default(),
        })
    }

    pub fn text_len(&self) -> usize {
        self.text.len()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sanderling: foreground lock acquisition for `Script#1`; signals background pre-compilers
    /// to yield until this waiter acquires the mutex.
    fn state_urgent(&self) -> MutexGuard<'_, State> {
        self.urgent_waiters.fetch_add(1, Ordering::AcqRel);
        let _guard = UrgentGuard(&self.urgent_waiters);
        self.state()
    }

    /// Hands over the tree the stubs made so far point into, and what is known of its names.
    pub fn keep(&self, alloc: Box<Allocator>, parts: Vec<Box<Allocator>>, found: Vec<Found<'static>>, tables: Tables) {
        *self.state() = State { tables, trees: if cfg!(feature = "forget-trees") { Vec::new() } else { vec![Tree { id: 0, alloc, _parts: parts, found, whole: None }] }, made: 1, settled: false };
    }
}

/// The scopes around a function, shared by its siblings.
pub(super) struct Around<'a> {
    /// Of the script the function is in.
    shared: Arc<Shared>,
    /// The branches of the script needed to be long: compiled again, a function that waits in the middle has to be the same.
    long: bool,
    levels: Box<[Level<'a>]>,
    classes: Box<[Arc<ClassInfo<'a>>]>,
    class_depth: u32,
    strict: bool,
    home: Option<&'static str>,
    eval_caller: EvalCaller,
}

/// A function in a syntax tree.
#[derive(Clone, Copy)]
pub(super) struct Found<'a> {
    id: Option<&'a BindingIdentifier<'a>>,
    params: &'a FormalParameters<'a>,
    body: Body<'a>,
}

pub(super) struct Stub {
    around: Arc<Around<'static>>,
    this: Option<NonZeroU64>,
    /// Part of the text, or one of the script's names.
    name: NonNull<u8>,
    name_len: u32,
    /// Where its parameters start.
    params: u32,
    /// Empty when there is none.
    source: Span,
    /// The function in the tree with this id.
    tree: u32,
    /// Its place among those found in that tree.
    found: u32,
    flavor: Flavor,
    /// Whether the function's own name is in scope.
    self_name: bool,
    /// Whether its home object is that of static methods, if it has one.
    home: Option<bool>,
    /// What it compiled to, for the next to load the script. A script loaded once drops its stubs as they are called. Only who holds the lock on
    /// `Shared::state` looks here.
    made: UnsafeCell<Option<Box<Table<Function>>>>,
}

// SAFETY: `name` lasts as long as `Shared`, and `made` is used under a lock. The rest is not tied to a thread.
unsafe impl Send for Stub {}
// SAFETY: as above.
unsafe impl Sync for Stub {}

// A page has tens of thousands of them, each in an `Arc`, and allocators have room for 80 bytes and 96.
const _: () = assert!(size_of::<Stub>() <= 64);

impl core::fmt::Debug for Stub {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Stub").field("params", &self.params).field("source", &self.source).finish_non_exhaustive()
    }
}

impl Deferred for Stub {
    fn compile(&self) -> Unit {
        let mut state = self.around.shared.state_urgent();
        // SAFETY: the lock is held for as long as this is used.
        let made = unsafe { &mut *self.made.get() };
        if let Some(cached) = made.as_deref() {
            // Sanderling: avoid locking/unpacking `ScriptText` when bytecode is already cached.
            return Unit { functions: cached.to_vec() };
        }
        let text = self.around.shared.text.read();
        let src = Source { text: &text, file: &self.around.shared.file };
        let trees = state.made;
        let unit = self.compile_now(&src, &mut state);
        // Sanderling: return the freshly compiled `Vec<Function>` directly and clone once into
        // `Table::from_slice` instead of moving into `Table` and `.to_vec()`-ing back out.
        *made = Some(Box::new(Table::from_slice(&unit.functions)));
        let new = state.trees.last().filter(|t| t.id >= trees && t.whole.is_none()).map(|t| (t.id, t.alloc.used_bytes()));
        drop(state);
        drop(text);
        if let Some((id, bytes)) = new {
            Late::add(&self.around.shared, id, bytes);
        }
        unit
    }

    fn release(&self) {
        // Taken: a function of the script is being compiled, and will be for a while yet.
        let Ok(mut state) = self.around.shared.state.try_lock() else { return };
        state.trees.retain(|t| t.id > 0 || t.whole.is_some());
        if !state.settled {
            state.settled = true;
            state.tables.settle();
        }
    }

    fn forget(&self) {
        let Ok(mut state) = self.around.shared.state.try_lock() else { return };
        state.trees = Vec::new();
        // SAFETY: the lock is held.
        let made = unsafe { (*self.made.get()).take() };
        // Its functions may be the last to hold what the lock is in.
        drop(state);
        drop(made);
    }
}

enum Outcome {
    Done(Unit),
    TooDeep,
    Refused(Error),
}

impl Stub {
    fn name(&self) -> &'static str {
        // SAFETY: from a `str` that lasts as long as `Shared`. The text it may be in is there while something is compiled.
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.name.as_ptr(), self.name_len as usize)) }
    }

    fn compile_now(&self, src: &Source<'_>, state: &mut State) -> Unit {
        let stack = STACK_BASE.saturating_add(self.around.shared.levels.saturating_mul(STACK_PER_LEVEL));
        // Sanderling: if the current thread already has enough native stack for this script's
        // nesting (plus `STACK_BASE` reserve), compile directly in place without bouncing onto
        // `crew::on_stack` + `Condvar::wait`.
        let floor = if available_stack_bytes() >= stack {
            0
        } else {
            stack_address().saturating_sub(stack_budget_here())
        };
        let what = match self.compile_within(src, state, floor) {
            Outcome::Done(unit) => return unit,
            Outcome::Refused(e) => e.to_string(),
            Outcome::TooDeep => {
                match crew::on_stack(stack, || self.compile_within(src, state, 0)) {
                    Ok(Outcome::Done(unit)) => return unit,
                    Ok(Outcome::Refused(e)) => e.to_string(),
                    Ok(Outcome::TooDeep) => unreachable!("no floor was given"),
                    Err(e) => format!("no stack for code that nests this deeply: {e}"),
                }
            }
        };
        Compiler::<'static, '_>::refusal(src, &Allocator::default(), &what)
    }

    /// Compiles the function without taking the native stack below `floor`, or on a stack that is large enough when that is 0.
    fn compile_within(&self, src: &Source<'_>, state: &mut State, floor: usize) -> Outcome {
        self.compile_within_collecting(src, state, floor, None)
    }

    /// Sanderling: as [`Self::compile_within`], optionally collecting inner deferred `Weak<Stub>`s
    /// for background Tree 0 pre-compilation.
    fn compile_within_collecting(&self, src: &Source<'_>, state: &mut State, floor: usize, deferred: Option<&mut Vec<Weak<Self>>>) -> Outcome {
        let before = state.made;
        let Some((at, found)) = self.find(src.text, state, floor) else { return Outcome::TooDeep };
        let tree = &mut state.trees[at];
        let (id, whole) = (tree.id, tree.whole.is_some());
        // SAFETY: the arena is boxed and outlives the compiler, which is dropped before the lock on it is released.
        let alloc: &'static Allocator = unsafe { &*core::ptr::from_ref::<Allocator>(&tree.alloc) };
        let mut all = core::mem::take(&mut tree.found);
        let made = self.write(src, alloc, &mut state.tables, id, found, floor, &mut all, &mut Vec::new(), deferred);
        state.trees[at].found = all;
        // The tree of the first pass goes with `release`, and others with `Late`: more functions in them may wait.
        if let Outcome::Done(unit) = &made
            && id >= before
            && !whole
            && (!unit.functions.iter().any(Function::waits) || alloc.used_bytes() > KEEP)
        {
            state.trees.remove(at);
        }
        made
    }

    /// Writes the code of the function found in tree `id`, in arena `alloc`. The functions in it that wait are added to `all` of the tree, and those that hold most of the script to `ahead`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a compilation")]
    fn write(&self, src: &Source<'_>, alloc: &'static Allocator, tables: &mut Tables, id: u32, found: Found<'static>, floor: usize, all: &mut Vec<Found<'static>>, ahead: &mut Vec<Arc<Self>>, mut deferred: Option<&mut Vec<Weak<Self>>>) -> Outcome {
        let before = all.len();
        for long in [self.around.long, true] {
            let mut c = Compiler::<'static, '_>::new(src, alloc, core::mem::take(tables), false, DebugInfo::Omit, long);
            c.lazy = Some(Arc::clone(&self.around.shared));
            c.tree = id;
            c.found = core::mem::take(all);
            c.floor = floor;
            let r = c.resume(self, found);
            *tables = c.tables;
            *all = c.found;
            if r.is_err() || c.overflow {
                all.truncate(before);
            }
            match r {
                Ok(()) if c.overflow => {}
                Ok(()) => {
                    ahead.append(&mut c.ahead);
                    if let Some(out) = deferred.as_deref_mut() {
                        out.append(&mut c.deferred_stubs);
                    }
                    // The first is this one.
                    c.unit[1..].iter_mut().filter(|f| f.deferred.is_none()).for_each(Function::settle);
                    return Outcome::Done(Unit { functions: c.unit });
                }
                Err(_) if c.too_deep => return Outcome::TooDeep,
                Err(e) => return Outcome::Refused(e),
            }
        }
        Outcome::Refused(src.unsupported(0, "a function whose branches outgrow 32 bits"))
    }

    /// The function in one of the trees there are, or in a new one, and which that is. None when making that may take the native stack below `floor`.
    fn find(&self, script: &str, state: &mut State, floor: usize) -> Option<(usize, Found<'static>)> {
        if let Some(at) = state.trees.iter().position(|t| t.id == self.tree) {
            return Some((at, state.trees[at].found[self.found as usize]));
        }
        if let Some((at, whole)) = state.trees.iter().enumerate().find_map(|(at, t)| Some((at, t.whole?))) {
            return Some((at, self.find_in(whole).expect("a function of the script")));
        }
        let shared = &*self.around.shared;
        let kind = if shared.module { SourceType::mjs() } else { SourceType::script() };
        let alloc = arena_for(self.source().map_or(script.len(), |at| at.end.saturating_sub(at.start) as usize));
        // SAFETY: the arena is boxed, and what borrows from it is used only while it is in `state`.
        let arena: &'static Allocator = unsafe { &*core::ptr::from_ref::<Allocator>(&*alloc) };
        let mut whole = None;
        // Sanderling: when `floor > 0`, allow nesting up to the current thread's usable stack
        // budget instead of hardcoded `LEVELS_HERE = 100`.
        let levels_here = if floor > 0 { stack_budget_here() / STACK_PER_LEVEL } else { usize::MAX };
        let found = match self.source().and_then(|at| Some((at, script.get(at.start as usize..at.end as usize)?))) {
            Some((at, text)) => {
                // Each level takes a character at least, and no part of a script nests deeper than all of it.
                if floor > 0 && text.len().min(shared.levels) > levels_here && !matches!(Nesting::of(text), Nesting::Known(n) | Nesting::Loose(n) if n <= levels_here) {
                    return None;
                }
                let alone = matches!(self.flavor.kind, Kind::Normal | Kind::Arrow);
                // A method is parsed as one of an object; one with a private name must be in a class.
                let around: &[(&str, &str)] = if alone { &[("", "")] } else { &[("({", "})"), ("(class{", "})")] };
                around.iter().find_map(|(before, after)| {
                    let text: &'static str = if alone {
                        // SAFETY: `shared` keeps the text for longer than any tree, and it is there when somebody looks at one.
                        unsafe { &*core::ptr::from_ref::<str>(text) }
                    } else {
                        arena.alloc_concat_strs_array([before, text, after])
                    };
                    let e = arena.alloc(Parser::new(arena, text, kind).parse_expression().ok()?);
                    let by = at.start.wrapping_sub(u32::try_from(before.len()).unwrap_or(0));
                    Move { by }.visit_expression(e);
                    self.find_in(&*e)
                })
            }
            None => None,
        };
        let found = found.or_else(|| {
            // What the text means depends on what is around it: `new.target` in an arrow function.
            if floor > 0 && shared.levels > levels_here {
                return None;
            }
            // SAFETY: `shared` keeps the text for longer than any tree, and it is there when somebody looks at one.
            let text: &'static str = unsafe { &*core::ptr::from_ref::<str>(script) };
            let program: &'static Program<'static> = arena.alloc(Parser::new(arena, text, kind).parse().program);
            whole = Some(program);
            Some(self.find_in(program).expect("a function of the script"))
        })?;
        state.trees.push(Tree { id: state.made, alloc, _parts: Vec::new(), found: Vec::new(), whole });
        state.made += 1;
        Some((state.trees.len() - 1, found))
    }

    fn source(&self) -> Option<Span> {
        (!self.source.is_empty()).then_some(self.source)
    }

    fn find_in(&self, tree: &'static impl Searched) -> Option<Found<'static>> {
        let mut f = Finder { params: self.params, found: None };
        tree.search(&mut f);
        f.found
    }
}

/// Compiles `stubs` of the first pass, and those in them that hold most of the script, without being asked: a bundle is one function, or a few in each other,
/// that the script calls at once. While the script is still being checked on another thread this takes no time of its own.
#[expect(clippy::too_many_arguments, reason = "the parts of eager stub compilation")]
pub(super) fn ahead(shared: &Arc<Shared>, src: &Source<'_>, alloc: &Allocator, tables: &mut Tables, levels: usize, all: &mut Vec<Found<'static>>, mut stubs: Vec<Arc<Stub>>, deferred_stubs: &mut Vec<Weak<Stub>>) {
    // SAFETY: the tree and the scopes in it are used only here, while it is there: what is made keeps no more of it than the first pass does.
    let alloc: &'static Allocator = unsafe { &*core::ptr::from_ref(alloc) };
    // Deeper text is compiled on a stack made for it.
    let floor = if levels > LEVELS_HERE { 0 } else { stack_address().saturating_sub(STACK_HERE) };
    while let Some(stub) = stubs.pop() {
        debug_assert!(Arc::ptr_eq(&stub.around.shared, shared));
        let found = all[stub.found as usize];
        if let Outcome::Done(unit) = stub.write(src, alloc, tables, 0, found, floor, all, &mut stubs, Some(deferred_stubs)) {
            let _state = shared.state();
            // SAFETY: the lock is held.
            unsafe { &mut *stub.made.get() }.get_or_insert_with(|| Box::new(unit.functions.into()));
        }
    }
}

/// Sanderling: bounded 2-thread background pool that pre-compiles deferred stubs using Tree 0
/// while `Script#1` executes top-level code, yielding immediately to foreground callers and
/// stopping cleanly as soon as Tree 0 is released (never re-parsing).
struct PrecompileJob {
    shared: Weak<Shared>,
    worklist: VecDeque<(Weak<Stub>, u8)>,
}

struct PrecompilePool {
    queue: Mutex<VecDeque<PrecompileJob>>,
    ready: Condvar,
}

const PRECOMPILE_WORKERS: usize = 2;
const PRECOMPILE_QUEUE_MAX: usize = 64;
const PRECOMPILE_MAX_DEPTH: u8 = 2;
const PRECOMPILE_WORKER_STACK: usize = 8 << 20;

fn precompile_pool() -> Option<&'static Arc<PrecompilePool>> {
    static POOL: OnceLock<Option<Arc<PrecompilePool>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool = Arc::new(PrecompilePool { queue: Mutex::default(), ready: Condvar::new() });
        let mut spawned = 0usize;
        for _ in 0..PRECOMPILE_WORKERS {
            let worker_pool = Arc::clone(&pool);
            if std::thread::Builder::new()
                .name(String::from("StubPrecompile"))
                .stack_size(PRECOMPILE_WORKER_STACK)
                .spawn(move || precompile_worker(&worker_pool))
                .is_ok()
            {
                spawned += 1;
            }
        }
        (spawned > 0).then_some(pool)
    })
    .as_ref()
}

pub(super) fn precompile(shared: &Arc<Shared>, stubs: Vec<Weak<Stub>>) {
    if cfg!(feature = "forget-trees") || stubs.is_empty() {
        return;
    }
    let Some(pool) = precompile_pool() else { return };
    let mut queue = pool.queue.lock().unwrap_or_else(PoisonError::into_inner);
    if queue.len() >= PRECOMPILE_QUEUE_MAX {
        return;
    }
    let worklist = stubs.into_iter().map(|s| (s, 0u8)).collect();
    queue.push_back(PrecompileJob { shared: Arc::downgrade(shared), worklist });
    drop(queue);
    pool.ready.notify_one();
}

fn precompile_worker(pool: &PrecompilePool) {
    loop {
        let mut job = {
            let mut queue = pool.queue.lock().unwrap_or_else(PoisonError::into_inner);
            while queue.is_empty() {
                queue = pool.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
            let Some(job) = queue.pop_front() else { continue };
            job
        };
        run_precompile_job(&mut job);
    }
}

fn run_precompile_job(job: &mut PrecompileJob) {
    let mut inner_stubs = Vec::new();
    while let Some((stub_weak, depth)) = job.worklist.pop_front() {
        let Some(shared) = job.shared.upgrade() else { break };
        while shared.urgent_waiters.load(Ordering::Acquire) > 0 {
            std::thread::yield_now();
        }
        let Some(stub) = stub_weak.upgrade() else { continue };
        let mut state = shared.state();
        // Sanderling: stop immediately once Tree 0 has been released — NEVER re-parse!
        if !state.trees.iter().any(|t| t.id == 0) {
            break;
        }
        if stub.tree != 0 {
            continue;
        }
        // SAFETY: `shared.state` lock is held for the entire access to `stub.made`.
        if unsafe { (*stub.made.get()).is_some() } {
            continue;
        }
        let text = shared.text.read();
        let src = Source { text: &text, file: &shared.file };
        let stack = STACK_BASE.saturating_add(shared.levels.saturating_mul(STACK_PER_LEVEL));
        let floor = if available_stack_bytes() >= stack {
            0
        } else {
            stack_address().saturating_sub(stack_budget_here())
        };
        inner_stubs.clear();
        let collect = (depth < PRECOMPILE_MAX_DEPTH).then_some(&mut inner_stubs);
        let outcome = stub.compile_within_collecting(&src, &mut state, floor, collect);
        let unit_to_drop = if let Outcome::Done(unit) = outcome {
            // SAFETY: `shared.state` is still held; no other thread can access `stub.made`.
            let made = unsafe { &mut *stub.made.get() };
            if made.is_none() {
                *made = Some(Box::new(Table::from_slice(&unit.functions)));
            }
            Some(unit)
        } else {
            None
        };
        // Drop `state` after each stub so foreground `Script#1` can acquire it within < 0.2 ms.
        drop(state);
        drop(text);
        drop(unit_to_drop);
        if depth < PRECOMPILE_MAX_DEPTH && !inner_stubs.is_empty() {
            for inner in inner_stubs.drain(..) {
                job.worklist.push_back((inner, depth + 1));
            }
        }
        drop(stub);
        drop(shared);
    }
}

/// Moves the positions of a tree.
struct Move {
    by: u32,
}

impl VisitMut<'_> for Move {
    fn visit_span(&mut self, it: &mut Span) {
        it.start = it.start.wrapping_add(self.by);
        it.end = it.end.wrapping_add(self.by);
    }
}

trait Searched {
    fn search(&'static self, f: &mut Finder);
}

impl Searched for Program<'static> {
    fn search(&'static self, f: &mut Finder) {
        f.visit_program(self);
    }
}

impl Searched for Expression<'static> {
    fn search(&'static self, f: &mut Finder) {
        f.visit_expression(self);
    }
}

/// Finds the function whose parameters start at `params`.
struct Finder {
    params: u32,
    found: Option<Found<'static>>,
}

impl Finder {
    fn is_in(&self, span: Span) -> bool {
        self.found.is_none() && span.start <= self.params && self.params < span.end
    }
}

impl Visit<'static> for Finder {
    fn visit_statement(&mut self, it: &Statement<'static>) {
        if self.is_in(it.span()) {
            walk::walk_statement(self, it);
        }
    }

    fn visit_expression(&mut self, it: &Expression<'static>) {
        if self.is_in(it.span()) {
            walk::walk_expression(self, it);
        }
    }

    fn visit_function(&mut self, it: &AstFunction<'static>, flags: ScopeFlags) {
        if it.params.span.start == self.params {
            // SAFETY: the whole tree is in the arena.
            let it: &'static AstFunction<'static> = unsafe { &*core::ptr::from_ref(it) };
            self.found = it.body.as_ref().map(|b| Found { id: it.id.as_ref(), params: &it.params, body: Body::Statements(&b.statements) });
        } else {
            walk::walk_function(self, it, flags);
        }
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'static>) {
        if it.params.span.start == self.params {
            // SAFETY: as above.
            let it: &'static ArrowFunctionExpression<'static> = unsafe { &*core::ptr::from_ref(it) };
            self.found = Some(Found { id: None, params: &it.params, body: (&it.body).into() });
        } else {
            walk::walk_arrow_function_expression(self, it);
        }
    }
}

impl<'a> From<&'a ArrowFunctionBody<'a>> for Body<'a> {
    fn from(body: &'a ArrowFunctionBody<'a>) -> Self {
        match body {
            ArrowFunctionBody::FunctionBody(b) => Self::Statements(&b.statements),
            e => Self::Expression(e.as_expression().expect("an arrow's body is a block or an expression")),
        }
    }
}

impl<'a> Compiler<'a, '_> {
    /// Whether a function of this kind can be compiled on its own. One with a direct `eval` in it cannot: what `eval` may see decides how everything around it is compiled.
    pub(super) fn can_compile_later(&self, flavor: Flavor, params: &FormalParameters<'a>, body: &Body<'a>) -> bool {
        self.lazy.is_some()
            && !self.tables.eval_fns.contains_key(&params.span.start)
            && matches!(flavor.kind, Kind::Normal | Kind::Arrow | Kind::Method | Kind::Getter | Kind::Setter)
            && matches!(body, Body::Statements(_) | Body::Expression(_))
    }

    /// Reserves a function's index in the unit and leaves its code for the first call.
    pub(super) fn defer(
        &mut self,
        name: &str,
        flavor: Flavor,
        this: Option<Key>,
        self_name: Option<&'a BindingIdentifier<'a>>,
        params: &'a FormalParameters<'a>,
        body: Body<'a>,
    ) -> Result<u32, Error> {
        if params.items.len() > usize::from(u16::MAX) {
            return Err(self.unsupported(params.span, "more than 65535 parameters"));
        }
        let length = params.items.iter().take_while(|i| i.initializer.is_none()).count();
        let index = self.open_function();
        let strict = flavor.strict || self.strict_here();
        let stub = self.stub(name, flavor, this, self_name, params, body);
        self.deferred_stubs.push(Arc::downgrade(&stub));
        self.next_home = None;
        let source = self.next_source.take();
        if source.is_some_and(|s| s.size() as usize > self.src.text.len() / 2) {
            self.ahead.push(Arc::clone(&stub));
        }
        self.unit[index] = Function {
            name: name.into(),
            kind: flavor.v8_kind(false),
            strict,
            length: u16::try_from(length).unwrap_or(u16::MAX),
            scope: None,
            source: source.map(|s| s.start..s.end),
            code: Arc::clone(&self.none),
            deferred: Some(stub),
        };
        Ok(u32::try_from(index).expect("fewer than 2^32 functions"))
    }

    /// What it takes to compile the function here on its own, later.
    pub(super) fn stub(
        &mut self,
        name: &str,
        flavor: Flavor,
        this: Option<Key>,
        self_name: Option<&'a BindingIdentifier<'a>>,
        params: &'a FormalParameters<'a>,
        body: Body<'a>,
    ) -> Arc<Stub> {
        let around = self.around();
        // SAFETY: `Around` keeps `shared`, and with it the text and the names the scopes borrow from (see `lasting`).
        let around = unsafe { core::mem::transmute::<Arc<Around<'a>>, Arc<Around<'static>>>(around) };
        let text = self.src.text;
        let at = name.as_ptr().addr().wrapping_sub(text.as_ptr().addr());
        let name = text.get(at..at.wrapping_add(name.len())).unwrap_or_else(|| self.names_alloc().alloc_str(name));
        let found = u32::try_from(self.found.len()).expect("fewer than 2^32 functions");
        self.found.push(Found { id: self_name, params, body });
        Arc::new(Stub {
            around,
            this: this.map(|key| NonZeroU64::new(key).expect("no position is the key of a `this`")),
            name: NonNull::from(name).cast(),
            name_len: u32::try_from(name.len()).expect("a script is shorter than 4 GiB"),
            params: params.span.start,
            source: self.next_source.unwrap_or_default(),
            tree: self.tree,
            found,
            flavor,
            self_name: self_name.is_some(),
            home: self.next_home.map(|home| home == Hidden::STATIC_HOME),
            made: UnsafeCell::default(),
        })
    }

    /// Where names go that must last as long as the script's functions.
    pub(super) fn names_alloc(&self) -> &'a Allocator {
        match &self.lazy {
            // SAFETY: what keeps a name keeps the script's `Shared` too. No other compiler of the script runs now.
            Some(shared) => unsafe { &*core::ptr::from_ref(&shared.names.0) },
            None => self.alloc,
        }
    }

    /// `name`, but not in the syntax tree, which goes before the functions that may refer to it are compiled.
    pub(super) fn lasting(&self, name: &'a str) -> &'a str {
        let Some(shared) = &self.lazy else { return name };
        match name {
            THIS => THIS,
            ARGUMENTS => ARGUMENTS,
            NEW_TARGET => NEW_TARGET,
            _ if shared.text.holds(name) => name,
            _ => self.names_alloc().alloc_str(name),
        }
    }

    /// The scopes here, as a function in them will see them. Siblings mostly share one copy.
    fn around(&mut self) -> Arc<Around<'a>> {
        let (strict, home, eval_caller) = self.frames.last().map_or((false, None, EvalCaller::default()), |f| (f.strict, f.home, f.eval_caller));
        if let Some(s) = &self.around
            && s.levels.len() == self.levels.len()
            && s.levels.last().zip(self.levels.last()).is_none_or(|(a, b)| Arc::ptr_eq(&a.names, &b.names) && a.dynamic == b.dynamic && a.switch == b.switch && a.context == b.context)
            && s.classes.len() == self.classes.len()
            && s.classes.last().zip(self.classes.last()).is_none_or(|(a, b)| Arc::ptr_eq(a, b))
            && (s.class_depth, s.strict, s.home, s.eval_caller) == (self.class_depth, strict, home, eval_caller)
        {
            return Arc::clone(s);
        }
        let levels = self.levels.iter().map(|l| Level { func: if matches!(l.func, 0 | usize::MAX) { l.func } else { OUTSIDE }, ..l.clone() }).collect();
        let shared = Arc::clone(self.lazy.as_ref().expect("only lazy scripts defer"));
        let s = Arc::new(Around { shared, long: self.long, levels, classes: self.classes.iter().cloned().collect(), class_depth: self.class_depth, strict, home, eval_caller });
        self.around = Some(Arc::clone(&s));
        s
    }

    /// The code of a function that throws `what`, for one that cannot be compiled.
    fn refusal(src: &Source<'_>, alloc: &Allocator, what: &str) -> Unit {
        let mut c = Compiler::new(src, alloc, Tables::default(), false, DebugInfo::Omit, false);
        let index = c.open_function();
        c.frames.push(Frame::new(index, "", Flavor::default(), 0, true, false));
        c.throw_type_error(what);
        c.close_function(None).expect("a function that only throws");
        Unit { functions: c.unit }
    }
}

/// `Level::func` of the functions around the one being compiled: neither it nor the top level.
const OUTSIDE: usize = usize::MAX - 1;

impl Compiler<'static, '_> {
    /// Compiles the function of `stub` as function 0 of the unit, in the scopes it was left in.
    fn resume(&mut self, stub: &Stub, found: Found<'static>) -> Result<(), Error> {
        let around = &stub.around;
        let mut outer = Frame::new(usize::MAX, "", Flavor::default(), 0, around.strict, false);
        outer.home = around.home;
        outer.eval_caller = around.eval_caller;
        self.frames.push(outer);
        self.levels.extend_from_slice(&around.levels);
        self.classes.extend(around.classes.iter().cloned());
        self.class_depth = around.class_depth;
        self.next_home = stub.home.map(|statik| if statik { Hidden::STATIC_HOME } else { Hidden::HOME });
        self.next_source = stub.source();
        self.function_now(stub.name(), stub.flavor, stub.this.map(NonZeroU64::get), found.id.filter(|_| stub.self_name), Some(found.params), found.body)?;
        Ok(())
    }
}
