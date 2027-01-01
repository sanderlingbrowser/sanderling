//! JS ⇒ the instruction set of Discussion #153: three-address code, no accumulator.
//!
//! Destination-driven: `expr(e, dst)` leaves the value of `e` in `dst`, `value(e)` in a register of its choice,
//! `effect(e)` nowhere. Contexts live in registers like everything else: entering a scope with a context puts the new
//! context in a register, leaving it just stops using that register, and a closure's context is read with `ctx.of`.
//!
//! Calls use the Lua window: the callee in `base`, the receiver in `base + 1`, the arguments after them.
//!
//! The scope analysis (`crate::scope`), the completion rewriter, the module layout and the function flavors live
//! beside it in the crate.

mod call;
mod class;
mod expr;
mod func;
mod iter;
mod lazy;
mod names;
mod pattern;
mod pieces;
mod stmt;

pub use lazy::forget_late_trees;
use alloc::sync::{Arc, Weak};

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use j8bytecode::{Code, Constant, Context, ContextVariable, Function, FunctionKind, Op, Runtime, ScopeInfo, ScopeType, Text, Unit, VariableMode, VariableRole};
use j8framework::{CodeKind, Error, ModuleInfo, ScriptText, Source};
use oxc_allocator::Allocator;
use oxc_ast::{AstKind, ast::Statement};
use oxc_parser::{Parser, ParserReturn};
use oxc_semantic::{SemanticBuilder, Stats};
use oxc_span::{GetSpan, SourceType, Span};

use crate::class_info::ClassInfo;
use crate::crew;
use crate::early;
use crate::emit::{Emitter, JumpTable, Label, Overflow, Reg};
use crate::eval::EvalCaller;
use crate::flavor::Flavor;
use crate::layout::{Layout, ModuleName};
use crate::names::{Named, Names};
use crate::nesting::Nesting;
use crate::scope::{Decls, Key, Outer, Resolver, Using};
pub(crate) use pieces::Pieces;

/// Whether to keep what a debugger needs: statement positions and local names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DebugInfo {
    #[default]
    Omit,
    Record,
}

/// Compiling a source into a unit of code.
pub trait Compile: Sized {
    fn compile(src: &Source<'_>, kind: CodeKind, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_direct(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_eval(src: &Source<'_>, kind: CodeKind, hidden: bool, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_module(src: &Source<'_>, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error>;

    /// As `compile` for a script, but functions are compiled when first called. A debugger needs all the code, so with one nothing waits.
    fn compile_lazily(text: &ScriptText, file: &str, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_module_lazily(text: &ScriptText, file: &str, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error>;
}

/// The completion tokens of a `finally`: what to do once it has run.
const COMPLETION_NORMAL: i32 = j8bytecode::ContinuationToken::FALLTHROUGH;
const COMPLETION_THROW: i32 = j8bytecode::ContinuationToken::RETHROW;
const COMPLETION_RETURN: i32 = 1;
/// `COMPLETION_ROUTE + n`: the `n`-th break or continue that left through the `finally`.
const COMPLETION_ROUTE: i32 = 2;

/// The resume modes `InlineGeneratorGetResumeMode` answers.
const RESUME_NEXT: i32 = 0;
const RESUME_RETURN: i32 = 1;
const RESUME_THROW: i32 = 2;

/// Where a declared name lives.
#[derive(Clone, Copy)]
enum Binding {
    Reg(Reg),
    Context(u32),
    Import(i32),
    /// The arguments from this one on, for a rest parameter, or [`Compiler::ARGUMENTS`] or [`Compiler::MAPPED`]. There is no object for them.
    Given(i16),
}

#[derive(Clone)]
struct Bound<'a> {
    name: &'a str,
    binding: Binding,
    constant: bool,
    /// The source position from which the binding is initialized: reads before it check for the hole.
    ready: Option<u32>,
    self_name: bool,
}

impl<'a> Named<'a> for Bound<'a> {
    fn name(&self) -> &'a str {
        self.name
    }
}

/// One scope.
#[derive(Clone)]
struct Level<'a> {
    /// The frame it belongs to; `usize::MAX` for the module scope, which is the module function's own context.
    func: usize,
    names: Arc<Names<'a, Bound<'a>>>,
    /// The register holding the scope's context, when it has one.
    context: Option<Reg>,
    /// The pool index of its `ScopeInfo`, when it has a context.
    scope: Option<u16>,
    /// Names not found here are looked up dynamically (`with`, sloppy direct eval).
    dynamic: bool,
    mark: u32,
    /// A `switch` scope: every read checks the hole, the cases may run in any order.
    switch: bool,
    locals: usize,
}

#[derive(Clone, Copy)]
struct Resolved<'a> {
    place: Place<'a>,
    constant: bool,
    /// `(ready, always)`: reads before `ready`, or every read when `always`, check for the hole.
    tdz: Option<(u32, bool)>,
}

impl Resolved<'_> {
    fn needs_check(&self, pos: u32) -> bool {
        match self.tdz {
            Some((ready, always)) => always || pos < ready,
            None => false,
        }
    }
}

#[derive(Clone, Copy)]
enum Place<'a> {
    Reg(Reg),
    /// Slot `slot` of the context `depth` hops out from the innermost one.
    Context {
        depth: u32,
        slot: u32,
    },
    Global(&'a str),
    Import(i32),
    /// As [`Binding::Given`].
    Given(i16),
    Lookup(&'a str),
}

/// A break / continue target.
struct Jump<'a> {
    labels: Vec<&'a str>,
    breakable: bool,
    continuable: bool,
    breaks: Label,
    continues: Label,
}

#[derive(Clone, Copy)]
struct Route<'a> {
    span: Span,
    label: Option<&'a str>,
    cont: bool,
}

struct Finally<'a> {
    /// The completion token: `COMPLETION_*`.
    token: Reg,
    /// The thrown or returned value.
    value: Reg,
    entry: Label,
    routes: Vec<Route<'a>>,
}

enum Control<'a> {
    Jump(Jump<'a>),
    Handler,
    Finally(Finally<'a>),
    /// An iterator record (`iter`, `iter + 1` its `next`, `iter + 2` done) to close when control leaves.
    Iterator(Reg),
}

enum Exit {
    Jump(usize),
    Finally(usize),
    Function,
}

/// The state of a function being compiled.
#[expect(clippy::struct_excessive_bools, reason = "state of a function being compiled: several unrelated flags")]
struct Frame<'a> {
    index: usize,
    e: Emitter,
    name: Text,
    flavor: Flavor,
    default_constructor: bool,
    length: u16,
    scope: Option<Box<ScopeInfo>>,
    /// The context the function's closure was created in (`ctx.of r0`).
    outer: Reg,
    controls: Vec<Control<'a>>,
    /// Those of the statement that comes next.
    labels: Vec<&'a str>,
    completion: Option<Reg>,
    /// What the `using` declarations of the innermost block with any add to.
    disposables: Option<Reg>,
    generator: Option<Reg>,
    /// Of a derived constructor: `new.target`, from the first instruction on.
    target: Option<Reg>,
    suspends: u32,
    resume_table: Option<JumpTable>,
    home: Option<&'static str>,
    eval_caller: EvalCaller,
    /// The function has a direct `eval` that may declare variables in it.
    sloppy_eval: bool,
    async_generator: bool,
    strict: bool,
    annexb: Vec<u32>,
    var_level: Option<usize>,
    eval: bool,
    prologue: bool,
    eval_parameter_scope: Option<u16>,
    simple_params: bool,
    formals: u16,
    param_dead_zone: u16,
    param_names: Vec<(&'a str, u16)>,
}

impl Frame<'_> {
    /// A frame whose code starts by reading its closure's context.
    fn new(index: usize, name: &str, flavor: Flavor, formals: u16, strict: bool, long: bool) -> Self {
        let mut e = Emitter::new(formals, 0, long);
        let outer = e.temp();
        e.op(Op::ContextOf, outer, Reg::CALLEE, 0);
        Self {
            index,
            e,
            name: name.into(),
            flavor,
            default_constructor: false,
            length: 0,
            scope: None,
            outer,
            controls: Vec::new(),
            labels: Vec::new(),
            completion: None,
            disposables: None,
            generator: None,
            target: None,
            suspends: 0,
            resume_table: None,
            home: None,
            sloppy_eval: false,
            eval_caller: EvalCaller::Script,
            async_generator: false,
            strict,
            annexb: Vec::new(),
            var_level: None,
            eval: false,
            prologue: false,
            eval_parameter_scope: None,
            simple_params: false,
            formals,
            param_dead_zone: 0,
            param_names: Vec::new(),
        }
    }

    fn finish(self, source: Option<Span>) -> Result<Function, Overflow> {
        Ok(Function {
            name: self.name,
            kind: self.flavor.v8_kind(self.default_constructor),
            strict: self.strict,
            length: self.length,
            scope: self.scope,
            source: source.map(|s| s.start..s.end),
            code: self.e.finish()?.into(),
            deferred: None,
        })
    }
}

/// What the first pass found out about a script, by source position.
#[derive(Default)]
struct Tables {
    used: HashSet<Key>,
    captured: Keys,
    /// See `crate::early::evals`.
    eval_fns: HashMap<u32, bool>,
    eval_this: HashSet<Key>,
    suspends: HashMap<u32, u32>,
    /// Where the names assigned in exactly one place are declared.
    written_once: HashSet<u32>,
    /// See `Resolver::lean`.
    lean: HashSet<Key>,
}

impl From<Resolver<'_>> for Tables {
    fn from(r: Resolver<'_>) -> Self {
        let Resolver { captured, used, eval_fns, eval_this, suspends, written_once, lean, .. } = r;
        Self { used, captured: captured.into(), eval_fns, eval_this, suspends, written_once, lean }
    }
}

impl Tables {
    /// Takes less memory from now on: only a few more functions of the script will be compiled.
    fn settle(&mut self) {
        // Of names in the text only the first pass asks whether they are used.
        self.used.retain(|&key| u32::try_from(key).is_err());
        self.used.shrink_to_fit();
        self.captured.settle();
        self.eval_fns.shrink_to_fit();
        self.eval_this.shrink_to_fit();
        self.suspends.shrink_to_fit();
        self.written_once.shrink_to_fit();
        self.lean.shrink_to_fit();
    }
}

/// A set of keys. Once it has settled, those of names in the text, which are positions, are in order in the least memory.
#[derive(Default)]
struct Keys {
    positions: Box<[u32]>,
    others: HashSet<Key>,
}

impl From<HashSet<Key>> for Keys {
    fn from(keys: HashSet<Key>) -> Self {
        Self { positions: Box::default(), others: keys }
    }
}

impl Keys {
    fn contains(&self, key: Key) -> bool {
        self.others.contains(&key) || u32::try_from(key).is_ok_and(|at| self.positions.binary_search(&at).is_ok())
    }

    fn insert(&mut self, key: Key) {
        self.others.insert(key);
    }

    /// Removes a key that is no position.
    fn remove(&mut self, key: Key) {
        debug_assert!(u32::try_from(key).is_err(), "a name in the text");
        self.others.remove(&key);
    }

    fn settle(&mut self) {
        let is_position = |key: &Key| u32::try_from(*key).is_ok();
        if self.others.iter().any(is_position) {
            let new = self.others.extract_if(is_position).filter_map(|key| u32::try_from(key).ok());
            let mut positions: Vec<u32> = self.positions.iter().copied().chain(new).collect();
            positions.sort_unstable();
            positions.dedup();
            self.positions = positions.into();
        }
        self.others.shrink_to_fit();
    }
}

pub(crate) struct Compiler<'a, 's> {
    src: &'s Source<'s>,
    alloc: &'a Allocator,
    tables: Tables,
    /// Where functions that wait for their first call find the script; absent, all are compiled at once.
    lazy: Option<Arc<lazy::Shared>>,
    around: Option<Arc<lazy::Around<'a>>>,
    /// The functions a module declares, with their numbers.
    declared: Vec<(&'a str, u32)>,
    /// The functions left for later that hold most of the program.
    ahead: Vec<Arc<lazy::Stub>>,
    /// Sanderling: weak references to every deferred stub created during this pass (and `ahead`)
    /// for async background Tree 0 pre-compilation.
    deferred_stubs: Vec<Weak<lazy::Stub>>,
    /// All that were found in the syntax tree.
    found: Vec<lazy::Found<'a>>,
    /// The syntax tree, of those `lazy` had.
    tree: u32,
    /// The next function is called where it stands.
    at_once: bool,
    /// Code that would take the native stack below this address is `too_deep` to compile here.
    floor: usize,
    too_deep: bool,
    class_depth: u32,
    unit: Vec<Function>,
    /// The code of the functions whose own is still to come.
    none: Arc<Code>,
    frames: Vec<Frame<'a>>,
    levels: Vec<Level<'a>>,
    /// The nullish exits of the optional chains being compiled.
    chains: Vec<Label>,
    completion_assign: HashSet<u32>,
    completion_reset: HashSet<u32>,
    /// The `try` statements whose `finally` may end with a jump, and whether it can end without one.
    completion_finally: HashMap<u32, bool>,
    for_init_text: Option<&'a str>,
    classes: Vec<Arc<ClassInfo<'a>>>,
    next_home: Option<&'static str>,
    next_source: Option<Span>,
    hidden: bool,
    /// The function at the second character does not see its own name: see `CodeKind::Function`.
    nameless: bool,
    debug: DebugInfo,
    /// Every branch goes through `jl`: set when a function's branches outgrew 16 bits.
    long: bool,
    /// A function's branches outgrew 16 bits: compile the unit again in long mode.
    overflow: bool,
}

/// Roughly where the native stack ends now.
#[inline]
pub(crate) fn stack_address() -> usize {
    let here = 0u8;
    core::ptr::from_ref(core::hint::black_box(&here)).addr()
}

/// Sanderling: bytes of native stack still available on the current thread before its reserved
/// stack limit. On Windows this queries `GetCurrentThreadStackLimits` (Win8+) so threads spawned
/// with a large stack (e.g. Servo's 32 MiB `Script#1`) compile directly in place instead of
/// bouncing onto a `Compiler` thread via `crew::on_stack`.
#[cfg(windows)]
pub(crate) fn available_stack_bytes() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let mut low = 0usize;
    let mut high = 0usize;
    // SAFETY: `low` and `high` are valid writable local `usize` variables;
    // `GetCurrentThreadStackLimits` writes the current thread's stack bounds into them.
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    let _ = high;
    core::ptr::from_ref(&low).addr().saturating_sub(low)
}

#[cfg(not(windows))]
pub(crate) fn available_stack_bytes() -> usize {
    STACK_BASE + LEVELS_HERE * STACK_PER_LEVEL
}

/// Placeholder for a function whose code is still being compiled.
fn pending(none: &Arc<Code>) -> Function {
    Function { name: "".into(), kind: FunctionKind::NormalFunction, strict: false, length: 0, scope: None, source: None, code: Arc::clone(none), deferred: None }
}

impl<'a, 's> Compiler<'a, 's> {
    fn new(src: &'s Source<'s>, alloc: &'a Allocator, tables: Tables, hidden: bool, debug: DebugInfo, long: bool) -> Self {
        Self {
            src,
            alloc,
            tables,
            lazy: None,
            declared: Vec::new(),
            around: None,
            ahead: Vec::new(),
            deferred_stubs: Vec::new(),
            found: Vec::new(),
            tree: 0,
            at_once: false,
            floor: 0,
            too_deep: false,
            class_depth: 0,
            unit: Vec::new(),
            none: Arc::default(),
            frames: Vec::new(),
            levels: Vec::new(),
            chains: Vec::new(),
            completion_assign: HashSet::default(),
            completion_reset: HashSet::default(),
            completion_finally: HashMap::default(),
            for_init_text: None,
            classes: Vec::new(),
            next_home: None,
            next_source: None,
            hidden,
            nameless: false,
            debug,
            long,
            overflow: false,
        }
    }
}

impl Compile for Unit {
    fn compile(src: &Source<'_>, kind: CodeKind, debug: DebugInfo) -> Result<Self, Error> {
        Compiler::compile_script(src, kind, None, false, debug, EvalCaller::default(), None)
    }

    fn compile_direct(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo) -> Result<Self, Error> {
        compile_direct_unit(src, strict, hidden, debug, &[], EvalCaller::default())
    }

    fn compile_eval(src: &Source<'_>, kind: CodeKind, hidden: bool, debug: DebugInfo) -> Result<Self, Error> {
        Compiler::compile_script(src, kind, None, hidden, debug, EvalCaller::default(), None)
    }

    fn compile_module(src: &Source<'_>, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error> {
        Compiler::compile_module(src, debug, None)
    }

    fn compile_lazily(text: &ScriptText, file: &str, debug: DebugInfo) -> Result<Self, Error> {
        let lazy = (debug == DebugInfo::Omit).then_some(text);
        Compiler::compile_script(&Source { text: &text.read(), file }, CodeKind::Script, None, false, debug, EvalCaller::default(), lazy)
    }

    fn compile_module_lazily(text: &ScriptText, file: &str, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error> {
        Compiler::compile_module(&Source { text: &text.read(), file }, debug, (debug == DebugInfo::Omit).then_some(text))
    }
}

/// A direct eval: `parameters` are the caller's parameter bindings a sloppy eval shares, `caller` what it may refer to.
pub fn compile_direct_unit(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo, parameters: &[ContextVariable], caller: EvalCaller) -> Result<Unit, Error> {
    Compiler::compile_script(src, if strict { CodeKind::StrictEval } else { CodeKind::Eval }, Some(parameters), hidden, debug, caller, None)
}

/// What the check for early errors tells.
struct Checked {
    /// Where the symbols with exactly one write reference are declared.
    written_once: HashSet<u32>,
}

impl Checked {
    /// What the parser says of a call that is assigned to.
    const CALL: &str = "Cannot assign to a call";

    /// About what minified code of this length holds, to reserve room at once. The checker would otherwise walk the whole tree first to count.
    /// Room that is not used costs next to nothing: it is never touched.
    fn room(text: &str) -> Stats {
        let one_in = |bytes: usize| u32::try_from(text.len() / bytes).unwrap_or(u32::MAX) + 8;
        Stats::new(one_in(3), one_in(30), one_in(25), one_in(7))
    }

    fn of(src: &Source<'_>, program: &oxc_ast::ast::Program<'_>, caller: EvalCaller, privates: &[String], calls: bool) -> Result<Self, Error> {
        let checked = SemanticBuilder::new().with_stats(Self::room(src.text)).with_build_nodes(caller.has_home() || calls).with_check_syntax_error(true).build(program);
        caller.check(src, program, &checked, privates)?;
        if calls {
            let semantic = &checked.semantic;
            let is_strict = |node: &&oxc_semantic::AstNode<'_>| matches!(node.kind(), AstKind::TSNonNullExpression(_)) && semantic.scoping().scope_flags(node.scope_id()).is_strict_mode();
            if let Some(node) = semantic.nodes().iter().find(is_strict) {
                return Err(src.syntax(Some(node.kind().span().start as usize), Self::CALL));
            }
        }
        let scoping = checked.semantic.scoping();
        let written_once = scoping.symbol_ids().filter(|&id| scoping.get_resolved_references(id).filter(|r| r.is_write()).count() == 1).map(|id| scoping.symbol_span(id).start).collect();
        Ok(Self { written_once })
    }

    /// Resolves the names of a program and writes its code. Unless the program is `plain`, or when it turns out to need it, it is checked for early errors first.
    fn compiling<'a>(
        plain: bool,
        check: impl Fn() -> Result<Self, Error>,
        resolve: impl FnOnce() -> Resolver<'a>,
        write: impl FnOnce(Resolver<'a>) -> Result<Written, Error>,
    ) -> Result<Written, Error> {
        if !plain {
            check()?;
            return write(resolve());
        }
        let r = resolve();
        if r.doubt {
            check()?;
        } else if cfg!(feature = "check-twice") {
            let full = check().unwrap_or_else(|e| panic!("no doubt about an error: {e}"));
            assert!(r.written_once.is_subset(&full.written_once), "names assigned once");
        }
        write(r)
    }
}

/// What the first pass over a script or module leaves.
struct Written {
    functions: Vec<Function>,
    overflow: bool,
    tables: Tables,
    /// Where the functions left for later find the script.
    shared: Option<Arc<lazy::Shared>>,
    /// Those functions in the tree: to be looked at only while it is there.
    found: Vec<lazy::Found<'static>>,
    /// Sanderling: deferred stubs collected from `functions` and `ahead`-expanded bundles.
    stubs: Vec<Weak<lazy::Stub>>,
}

impl Written {
    /// The unit, unless it has to be compiled again in long mode. `alloc` has the syntax tree.
    fn unit(self, alloc: Box<Allocator>, pieces: Option<&Pieces<'_>>) -> Option<Unit> {
        if let Some(s) = self.shared {
            s.keep(alloc, pieces.map(Pieces::trees).unwrap_or_default(), self.found, self.tables);
            // Sanderling: asynchronously pre-compile deferred stubs using Tree 0 on background
            // threads for large lazy scripts (`>= 32 KiB`, `>= 16` stubs) while `Script#1` runs.
            if !self.overflow && s.text_len() >= 32 * 1024 && self.stubs.len() >= 16 {
                lazy::precompile(&s, self.stubs);
            }
        }
        (!self.overflow).then_some(Unit { functions: self.functions })
    }
}

/// Code that nests no deeper is compiled on the stack of the caller.
const LEVELS_HERE: usize = 100;

/// Code that nests deeper is refused.
pub(crate) const MAX_LEVELS: usize = 20_000;

/// As `MAX_LEVELS`, for text whose nesting is not known well: a large program may seem to nest this deeply.
///
/// Of the stack for it only the addresses are taken. What makes the nesting unknown may be at the start of a program of many megabytes.
const MAX_LOOSE_LEVELS: usize = 2_000_000;

/// The most native stack one level takes in the parser and in what follows it, with room to spare.
pub(crate) const STACK_PER_LEVEL: usize = if cfg!(debug_assertions) { 64 << 10 } else { 8 << 10 };

pub(crate) const STACK_BASE: usize = 1 << 20;

/// An arena for the tree of a text of this length, and what goes with it.
///
/// If it is not a short one, there is room for all of it from the start: arenas grow by larger and larger chunks, which an
/// allocator puts next to data that lasts, and then it keeps their memory. Of what is too much only the addresses are taken.
fn arena_for(text: usize) -> Box<Allocator> {
    const SHORT: usize = 2 << 10;
    /// Allocators have pages for this alone.
    const LEAST: usize = 1 << 20;
    const MOST: usize = 32 << 20;
    /// Of the arena, for one of the text.
    const EACH: usize = 12;
    Box::new(if text <= SHORT { Allocator::default() } else { Allocator::with_capacity((text * EACH).clamp(LEAST, MOST)) })
}


impl Compiler<'_, '_> {
    /// A script, or the code of an indirect / direct eval. With `text`, the same as `src.text`, functions wait for their first call.
    pub(crate) fn compile_script(
        src: &Source<'_>,
        kind: CodeKind,
        direct_parameters: Option<&[ContextVariable]>,
        hidden: bool,
        debug: DebugInfo,
        caller: EvalCaller,
        text: Option<&ScriptText>,
    ) -> Result<Unit, Error> {
        Self::with_stack_for(src, text.is_some(), false, |levels, pieces| {
            let mut long = false;
            loop {
                match Self::script_once(src, kind, direct_parameters, hidden, debug, caller, long, text.map(|t| (t, levels)), pieces)? {
                    Some(unit) => return Ok(unit),
                    None if !long => long = true,
                    None => return Err(src.unsupported(0, "a function whose branches outgrow 32 bits")),
                }
            }
        })
    }

    /// Runs `compile` with the native stack the nesting of `src` may take: here when it is little, else on a thread of its own. `compile` is told the nesting,
    /// and given what other threads parse of a large text that is to be compiled lazily.
    fn with_stack_for<R: Send>(src: &Source<'_>, lazily: bool, module: bool, compile: impl FnOnce(usize, Option<&Pieces<'_>>) -> Result<R, Error> + Send) -> Result<R, Error> {
        let threads = if lazily { Pieces::threads(src.text) } else { 0 };
        if threads == 0 {
            return Self::on_stack_for(src, Nesting::of(src.text), |levels| compile(levels, None));
        }
        let pieces = Pieces::new(src.text, module);
        crew::scope(|s| {
            for _ in 0..threads {
                pieces.help(s);
            }
            let nesting = Nesting::with_pieces(src.text, pieces.size(), &mut |piece| pieces.add(piece));
            pieces.complete();
            Self::on_stack_for(src, nesting, |levels| compile(levels, Some(&pieces)))
        })
    }

    fn on_stack_for<R: Send>(src: &Source<'_>, nesting: Nesting, compile: impl FnOnce(usize) -> Result<R, Error> + Send) -> Result<R, Error> {
        let levels = match nesting {
            Nesting::Known(n) | Nesting::Loose(n) if n <= LEVELS_HERE => return compile(n),
            Nesting::Known(n) if n <= MAX_LEVELS => n,
            Nesting::Loose(n) if n <= MAX_LOOSE_LEVELS => n,
            Nesting::Known(_) | Nesting::Loose(_) => return Err(Error::Range(format!("{}: the code nests too deeply", src.file))),
        };
        let needed = STACK_BASE.saturating_add(levels.saturating_mul(STACK_PER_LEVEL));
        // Sanderling: if the current thread already has enough native stack (with `STACK_BASE`
        // reserve, e.g. Servo's 32 MiB `Script#1`), compile directly on this thread instead of
        // bouncing onto a `Compiler` thread and stalling on `Condvar::wait`.
        if available_stack_bytes() >= needed {
            return compile(levels);
        }
        crew::on_stack(needed, || compile(levels))
            .unwrap_or_else(|e| Err(Error::Range(format!("{}: no stack for code that nests {levels} levels: {e}", src.file))))
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of a compilation")]
    fn script_once(
        src: &Source<'_>,
        kind: CodeKind,
        direct_parameters: Option<&[ContextVariable]>,
        hidden: bool,
        debug: DebugInfo,
        caller: EvalCaller,
        long: bool,
        text: Option<(&ScriptText, usize)>,
        pieces: Option<&Pieces<'_>>,
    ) -> Result<Option<Unit>, Error> {
        let allocator = arena_for(src.text.len());
        let (direct_parameters, told) = direct_parameters.map(ClassInfo::split).unzip();
        let told = told.unwrap_or_default();
        let privates = ClassInfo::told_names(told);
        let mut ret = Self::parse(&allocator, src.text, false, pieces);
        // Code that is not strict may assign to calls: it throws when it gets there.
        let calls = ret.diagnostics.iter().any(|d| d.message == Checked::CALL);
        let is_fine = |message: &str| caller.in_function() && message == "Unexpected new.target expression" || kind != CodeKind::StrictEval && message == Checked::CALL;
        if let Some(d) = ret.diagnostics.iter().find(|d| ret.fatal_error || !is_fine(&d.message)) {
            return Err(src.syntax(d.labels.first().map(|l| l.offset() as usize), d));
        }
        // The checks know of strict code only what the text says.
        let inherits = kind == CodeKind::StrictEval && !Flavor::use_strict(&ret.program.directives);
        if inherits {
            // It is not in the text, so it has no place there.
            let strict = Self::parse(&allocator, "'use strict'", false, None).program.directives.pop().map(|mut d| {
                (d.span, d.expression.span) = Default::default();
                d
            });
            ret.program.directives.extend(strict);
            Checked::of(src, &ret.program, caller, &privates, false)?;
            ret.program.directives.pop();
        }
        let program = &ret.program;
        let strict = kind == CodeKind::StrictEval || Flavor::use_strict(&program.directives);
        let local = (kind != CodeKind::Script).then(|| Decls::eval_local(&program.body, strict));
        let written = Checked::compiling(
            kind == CodeKind::Script && caller == EvalCaller::default() && !calls,
            || if inherits { Ok(Checked { written_once: HashSet::default() }) } else { Checked::of(src, program, caller, &privates, calls) },
            || {
                let doubt = early::is_doubtful(program, false, strict);
                let around = Outer { this: Decls::PROGRAM_THIS, local: local.as_ref(), names: None };
                let mut r = Resolver::script(src.text, &program.body, &allocator, around, strict, early::evals(program), kind == CodeKind::Function, text.map(|(_, levels)| levels));
                r.doubt |= doubt;
                r
            },
            |r| {
                let mut c = Compiler::first(src, &allocator, r, hidden, debug, long, text, false);
                c.classes = ClassInfo::from_told(told, &allocator);
                c.nameless = kind == CodeKind::Function;
                c.script(program, local.as_ref(), strict, direct_parameters, caller)?;
                Ok(c.written(text))
            },
        )?;
        drop(ret);
        Ok(written.unit(allocator, pieces))
    }

    pub(crate) fn compile_module(src: &Source<'_>, debug: DebugInfo, text: Option<&ScriptText>) -> Result<(Unit, ModuleInfo), Error> {
        Self::with_stack_for(src, text.is_some(), true, |levels, pieces| {
            let mut long = false;
            loop {
                match Self::module_once(src, debug, long, text.map(|t| (t, levels)), pieces)? {
                    Some(done) => return Ok(done),
                    None if !long => long = true,
                    None => return Err(src.unsupported(0, "a function whose branches outgrow 32 bits")),
                }
            }
        })
    }

    fn module_once(src: &Source<'_>, debug: DebugInfo, long: bool, text: Option<(&ScriptText, usize)>, pieces: Option<&Pieces<'_>>) -> Result<Option<(Unit, ModuleInfo)>, Error> {
        let allocator = arena_for(src.text.len());
        let ret = Self::parse(&allocator, src.text, true, pieces);
        if let Some(d) = ret.diagnostics.first() {
            return Err(src.syntax(d.labels.first().map(|l| l.offset() as usize), d));
        }
        let program = &ret.program;
        let (names, info) = Layout::of(program);
        if names.len() >= usize::from(u16::MAX) - Context::MIN_SLOTS as usize {
            return Err(src.unsupported(0, "a module with more than 65536 names"));
        }
        let order: Vec<&str> = names.iter().map(|&(n, _)| n).collect();
        let suspends = core::cell::Cell::new(0);
        let mut functions = Vec::new();
        let written = Checked::compiling(
            true,
            || Checked::of(src, program, EvalCaller::default(), &[], false),
            || {
                let doubt = early::is_doubtful(program, true, true);
                let around = Outer { this: Decls::PROGRAM_THIS, local: None, names: Some(core::slice::from_ref(&order)) };
                let mut r = Resolver::script(src.text, &program.body, &allocator, around, true, early::evals(program), false, text.map(|(_, levels)| levels));
                r.doubt |= doubt;
                r
            },
            |r| {
                let suspend_count = r.suspend_count;
                suspends.set(suspend_count);
                let mut c = Compiler::first(src, &allocator, r, false, debug, long, text, true);
                let bound = names
                    .iter()
                    .map(|&(name, n)| match n {
                        ModuleName::Slot { slot, lexical, constant } => {
                            Bound { name: c.lasting(name), binding: Binding::Context(Context::MIN_SLOTS + u32::from(slot)), constant, ready: lexical.then_some(u32::MAX), self_name: false }
                        }
                        ModuleName::Import(i) => Bound { name: c.lasting(name), binding: Binding::Import(-1 - i32::from(i)), constant: true, ready: None, self_name: false },
                    })
                    .collect();
                c.levels.push(Level { func: usize::MAX, names: Arc::new(bound), context: None, scope: None, dynamic: false, mark: 0, switch: false, locals: usize::MAX });
                // Keep names in slot order so direct eval can resolve the same bindings as module code.
                let variables = names
                    .iter()
                    .filter_map(|&(name, binding)| match binding {
                        ModuleName::Slot { lexical, constant, .. } => {
                            let mode = if constant {
                                VariableMode::Const
                            } else if lexical {
                                VariableMode::Let
                            } else {
                                VariableMode::Var
                            };
                            Some(ContextVariable { name: name.into(), mode, role: VariableRole::Local })
                        }
                        ModuleName::Import(_) => None,
                    })
                    .collect();
                let scope = ScopeInfo { scope_type: Some(ScopeType::ModuleScope), variables, has_extension: false };
                c.module_body(program, suspend_count, scope)?;
                functions.extend(c.declared.iter().filter_map(|&(name, n)| match names.get(name) {
                    Some(&(_, ModuleName::Slot { slot, .. })) => Some((slot, n)),
                    _ => None,
                }));
                Ok(c.written(text))
            },
        )?;
        drop(ret);
        Ok(written.unit(allocator, pieces).map(|unit| (unit, ModuleInfo { top_level_await: suspends.get() > 0, functions, ..info })))
    }

    fn parse<'a>(alloc: &'a Allocator, text: &'a str, module: bool, pieces: Option<&'a Pieces<'_>>) -> ParserReturn<'a> {
        let parser = Parser::new(alloc, text, if module { SourceType::mjs() } else { SourceType::script() }).with_options(Pieces::options());
        match pieces {
            Some(pieces) => parser.parse_with(pieces),
            None => parser.parse(),
        }
    }

    /// The compiler for the first pass over `src`. With `text` functions wait for their first call, unless it takes much of the native stack to walk to them.
    #[expect(clippy::too_many_arguments, reason = "the parts of a compilation")]
    fn first<'a, 's>(src: &'s Source<'s>, alloc: &'a Allocator, r: Resolver<'a>, hidden: bool, debug: DebugInfo, long: bool, text: Option<(&ScriptText, usize)>, module: bool) -> Compiler<'a, 's> {
        let shallow = r.stack_used() <= lazy::SHALLOW;
        let mut c = Compiler::new(src, alloc, r.into(), hidden, debug, long);
        c.lazy = text.filter(|_| shallow).map(|(t, levels)| lazy::Shared::new(t.clone(), src.file, levels, module));
        c
    }

    /// What the first pass made, with the functions around most of the program compiled too: those are what a bundle calls first.
    fn written(self, text: Option<(&ScriptText, usize)>) -> Written {
        let Self { src, alloc, mut unit, overflow, mut tables, lazy, ahead, mut deferred_stubs, found, .. } = self;
        // SAFETY: as `Written::found` says.
        let mut found = unsafe { core::mem::transmute::<Vec<lazy::Found<'_>>, Vec<lazy::Found<'static>>>(found) };
        if let (Some(shared), Some((_, levels)), false) = (&lazy, text, overflow) {
            lazy::ahead(shared, src, alloc, &mut tables, levels, &mut found, ahead, &mut deferred_stubs);
        }
        if lazy.is_some() {
            unit.iter_mut().for_each(Function::settle);
        }
        Written { functions: unit, overflow, tables, shared: lazy, found, stubs: deferred_stubs }
    }
}

impl<'a> Compiler<'a, '_> {
    fn unsupported(&self, span: Span, what: &str) -> Error {
        self.src.unsupported(span.start, what)
    }

    fn frame(&mut self) -> &mut Frame<'a> {
        self.frames.last_mut().expect("inside a function")
    }

    fn e(&mut self) -> &mut Emitter {
        &mut self.frame().e
    }

    /// Starts compiling a function: reserves its index in the unit.
    fn open_function(&mut self) -> usize {
        self.unit.push(pending(&self.none));
        self.unit.len() - 1
    }

    /// Finishes the innermost frame into its reserved index.
    fn close_function(&mut self, source: Option<Span>) -> Result<u32, Error> {
        let f = self.frames.pop().expect("the function's frame");
        let index = f.index;
        match f.finish(source) {
            Ok(function) => self.unit[index] = function,
            Err(Overflow::Branches) => self.overflow = true,
            Err(Overflow::Limits) => return Err(self.unsupported(source.unwrap_or_default(), "a function with more than 65536 registers or scopes")),
        }
        Ok(u32::try_from(index).expect("fewer than 2^32 functions"))
    }

    /// Fails when the native stack has grown past `floor`.
    #[inline]
    fn check_stack(&mut self) -> Result<(), Error> {
        if stack_address() < self.floor {
            self.too_deep = true;
            return Err(self.src.unsupported(0, "code that nests this deeply"));
        }
        Ok(())
    }

    fn strict_here(&self) -> bool {
        self.strict() || self.class_depth > 0
    }

    fn strict(&self) -> bool {
        self.frames.last().is_some_and(|f| f.strict)
    }

    fn eval_caller(&self) -> EvalCaller {
        self.frames.last().map_or(EvalCaller::default(), |f| f.eval_caller)
    }

    fn function_can_eval(&self, span: Span) -> bool {
        self.tables.eval_this.contains(&Decls::this_key(span))
    }

    fn eval_parameter_scope(&self) -> Option<u16> {
        self.frames.last().and_then(|f| f.eval_parameter_scope)
    }

    /// The variables of the scope at `index` of the constants.
    fn scope_variables(&mut self, index: u16) -> Vec<ContextVariable> {
        match self.e().constant_at(index) {
            Some(Constant::Scope(scope)) => scope.variables.to_vec(),
            _ => Vec::new(),
        }
    }

    // ---- registers and the pool ----

    fn temp(&mut self) -> Reg {
        self.e().temp()
    }

    fn temps(&mut self, n: u16) -> Reg {
        self.e().temps(n)
    }

    fn mark(&mut self) -> u32 {
        self.e().mark()
    }

    /// Releases `r` and every temporary allocated after it.
    fn release(&mut self, r: Reg) {
        self.e().release_to(u32::from(r.0));
    }

    fn release_to(&mut self, mark: u32) {
        self.e().release_to(mark);
    }

    fn constant(&mut self, c: Constant) -> u32 {
        self.e().constant(c)
    }

    /// As [`Self::constant`], for an instruction that has only 16 bits for it.
    fn near(&mut self, c: Constant) -> u16 {
        self.e().near(c)
    }

    fn name(&mut self, s: &str) -> u32 {
        self.e().name(s)
    }

    // ---- instructions ----

    fn op(&mut self, op: Op, d: Reg, a: Reg, b: Reg) {
        self.e().op(op, d, a, b.0);
    }

    /// `I` / `R` with a non-register third field: an immediate, a pool index or a count.
    fn op_n(&mut self, op: Op, d: Reg, a: Reg, n: u16) {
        self.e().op(op, d, a, n);
    }

    /// `U` with a pool index.
    fn op_k(&mut self, op: Op, d: Reg, k: u32) {
        self.e().wide(op, d, k);
    }

    /// A small constant as the bits of a 16-bit immediate field.
    fn imm(v: i32) -> u16 {
        i16::try_from(v).expect("a 16-bit immediate").cast_unsigned()
    }

    fn mov(&mut self, d: Reg, a: Reg) {
        self.e().mov(d, a);
    }

    fn undefined(&mut self, d: Reg) {
        self.e().wide(Op::LoadUndefined, d, 0);
    }

    fn null(&mut self, d: Reg) {
        self.e().wide(Op::LoadNull, d, 0);
    }

    fn hole(&mut self, d: Reg) {
        self.e().wide(Op::LoadHole, d, 0);
    }

    fn boolean(&mut self, d: Reg, b: bool) {
        self.e().wide(if b { Op::LoadTrue } else { Op::LoadFalse }, d, 0);
    }

    fn int(&mut self, d: Reg, v: i32) {
        self.e().wide(Op::LoadInt, d, v.cast_unsigned());
    }

    fn number(&mut self, d: Reg, v: f64) {
        #[expect(clippy::cast_possible_truncation, reason = "checked to round-trip exactly")]
        let i = v as i32;
        if f64::from(i).to_bits() == v.to_bits() {
            self.int(d, i);
        } else {
            let k = self.constant(Constant::Number(v));
            self.op_k(Op::LoadConst, d, k);
        }
    }

    fn string(&mut self, d: Reg, s: &str) {
        let k = self.name(s);
        self.op_k(Op::LoadConst, d, k);
    }

    fn load_const(&mut self, d: Reg, k: u32) {
        self.op_k(Op::LoadConst, d, k);
    }

    /// Runtime function `f` with `argc` arguments from `base`; the result is in `base`.
    fn runtime(&mut self, f: Runtime, base: Reg, argc: u16) {
        self.e().op3(Op::CallRuntime, f as u16, argc, base.0);
    }

    /// Runtime function `f` with no arguments, for its effect (it throws).
    fn runtime0(&mut self, f: Runtime) {
        let base = self.temp();
        self.runtime(f, base, 0);
        self.release(base);
    }

    /// Runtime function `f` with the arguments copied from `args`; the result is in `d`.
    fn runtime_with(&mut self, f: Runtime, args: &[Reg], d: Reg) {
        let n = u16::try_from(args.len()).expect("a handful of arguments");
        let base = self.temps(n.max(1));
        for (i, &a) in (0u16..).zip(args) {
            self.mov(base.offset(i), a);
        }
        self.runtime(f, base, n);
        self.mov(d, base);
        self.release(base);
    }

    /// `d = base(base + 1, base + 2…)` with `argc` arguments. The window must be the topmost live registers: the
    /// callee's frame starts at `base`, so everything from `base` up is dead after the call.
    fn call_window(&mut self, d: Reg, base: Reg, argc: u16) {
        self.e().op3(Op::Call, d.0, argc, base.0);
    }

    /// `d = callee.call(receiver, args…)` through a fresh window; no receiver is `undefined`.
    fn call_with(&mut self, d: Reg, callee: Reg, receiver: Option<Reg>, args: &[Reg]) {
        let n = u16::try_from(args.len()).expect("a handful of arguments");
        let w = self.temps(n + 2);
        self.mov(w, callee);
        match receiver {
            Some(r) => self.mov(w.offset(1), r),
            None => self.undefined(w.offset(1)),
        }
        for (i, &a) in (2u16..).zip(args) {
            self.mov(w.offset(i), a);
        }
        self.call_window(d, w, n);
        self.release(w);
    }

    /// `named d, obj, #name`; `keyed`, with the name in a register, if the pool has it where 16 bits do not reach.
    fn op_named(&mut self, named: Op, keyed: Op, d: Reg, obj: Reg, name: &str) {
        let k = self.name(name);
        if let Ok(k) = u16::try_from(k) {
            self.op_n(named, d, obj, k);
        } else {
            let key = self.temp();
            self.e().operand(key, k);
            self.op(keyed, d, obj, key);
            self.release(key);
        }
    }

    fn get_named(&mut self, d: Reg, obj: Reg, name: &str) {
        self.op_named(Op::GetNamed, Op::GetKeyed, d, obj, name);
    }

    /// `obj.name = value`, strict or sloppy as the code around it.
    fn set_named(&mut self, value: Reg, obj: Reg, name: &str) {
        let (named, keyed) = if self.strict_here() { (Op::SetNamed, Op::SetKeyed) } else { (Op::SetNamedSloppy, Op::SetKeyedSloppy) };
        self.op_named(named, keyed, value, obj, name);
    }

    /// `obj[key] = value`, strict or sloppy as the code around it.
    fn set_keyed(&mut self, value: Reg, obj: Reg, key: Reg) {
        let op = if self.strict_here() { Op::SetKeyed } else { Op::SetKeyedSloppy };
        self.op(op, value, obj, key);
    }

    fn define_named(&mut self, value: Reg, obj: Reg, name: &str) {
        self.op_named(Op::DefineNamed, Op::DefineKeyed, value, obj, name);
    }

    /// A dynamically scoped access to `name`, looked up from the innermost context: `op d, ctx, #name`.
    fn lookup_op(&mut self, op: Op, d: Reg, name: &str) {
        let k = self.near(Constant::String(name.into()));
        let ctx = self.context();
        self.op_n(op, d, ctx, k);
    }

    /// `B` with one register: `jt`, `jf`, `jundef`, `jnullish`, `jreceiver`…
    fn branch_if(&mut self, op: Op, a: Reg, label: &mut Label) {
        self.e().branch(op, a.0, 0, label);
    }

    fn jump(&mut self, label: &mut Label) {
        self.e().jump(label);
    }

    fn bind(&mut self, label: &mut Label) {
        self.e().bind(label);
    }

    fn at(&mut self, pos: u32) {
        self.e().at(pos);
    }

    fn at_name(&mut self, pos: u32) {
        self.e().at_name(pos);
    }

    fn throw_type_error(&mut self, message: &str) {
        let k = self.name(message);
        let arg = self.temp();
        self.load_const(arg, k);
        self.runtime(Runtime::ThrowTypeError, arg, 1);
        self.release(arg);
    }

    fn throw_const_assign(&mut self) {
        self.runtime0(Runtime::ThrowConstAssignError);
    }

    /// The register holding the innermost context.
    fn context(&self) -> Reg {
        let cur = self.frames.len() - 1;
        let f = self.frames.last().expect("inside a function");
        self.levels.iter().rev().take_while(|l| l.func == cur).find_map(|l| l.context).unwrap_or(f.outer)
    }

    /// `d = ` a closure of function `index` in the innermost context.
    fn closure(&mut self, d: Reg, index: u32) {
        let k = self.constant(Constant::Function(index));
        let ctx = self.context();
        if let Ok(k) = u16::try_from(k) {
            self.op_n(Op::NewClosure, d, ctx, k);
        } else {
            self.mov(d, ctx);
            self.op_k(Op::NewClosureFar, d, k);
        }
    }

    fn statements(&mut self, stmts: &'a [Statement<'a>]) -> Result<(), Error> {
        self.disposing(Using::in_list(stmts), |c| stmts.iter().try_for_each(|s| c.statement(s)))
    }
}

#[cfg(test)]
mod tests {
    use j8bytecode::{Asm, Unit};
    use j8framework::{CodeKind, Source};

    use super::Compiler;
    use super::DebugInfo;
    use crate::eval::EvalCaller;

    fn compile(text: &str) -> Unit {
        let src = Source { text, file: "test.js" };
        Compiler::compile_script(&src, CodeKind::Script, None, false, DebugInfo::Omit, EvalCaller::default(), None).expect("compiles")
    }

    fn listing(unit: &Unit, f: usize) -> String {
        Asm::print(&unit.functions[f].code.insns).expect("valid instructions")
    }

    #[test]
    fn three_address_arithmetic() {
        let unit = compile("function f(a, b) { return a + b * 2; }");
        let text = listing(&unit, 1);
        println!("{text}");
        assert!(text.contains("mul"), "{text}");
        assert!(text.contains("add"), "{text}");
        assert!(text.contains("ret"), "{text}");
    }

    /// Prints the code of the script in `J8_LIST` (a file path or the source itself): a debugging aid.
    #[test]
    #[ignore = "a debugging aid: J8_LIST=<file or source> cargo test -p j8compiler list -- --ignored --nocapture"]
    fn list() {
        let Some(arg) = std::env::var_os("J8_LIST") else { return };
        let arg = arg.to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&arg).unwrap_or(arg);
        let unit = compile(&text);
        for (i, f) in unit.functions.iter().enumerate() {
            println!("== {i} {} params={} registers={} handlers={:?}", &*f.name, f.code.params, f.code.registers, f.code.handlers);
            for (k, c) in f.code.constants.iter().enumerate() {
                println!("  #{k} {c:?}");
            }
            println!("{}", Asm::print(&f.code.insns).expect("valid instructions"));
        }
    }

    #[test]
    fn samples_print() {
        for text in [
            "function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }",
            "function g(o) { return o.x.y(1, 2); }",
            "function* h() { yield 1; }",
            "async function k(p) { return await p; }",
            "class A { #x = 1; m() { return this.#x; } }",
            "try { f(); } catch (e) { g(e); } finally { h(); }",
            "for (const [a, b] of m) print(a, b);",
        ] {
            let unit = compile(text);
            for (i, f) in unit.functions.iter().enumerate() {
                println!("== {text} :: {i} {}\n{}", &*f.name, Asm::print(&f.code.insns).expect("valid instructions"));
            }
        }
    }

    /// Compiles every script of test262's `language` and `built-ins` directories: the compiler must not panic and must
    /// emit only well-formed instructions.
    #[test]
    #[ignore = "walks test262; run with --ignored"]
    fn test262_compiles() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "js") && !p.to_string_lossy().contains("_FIXTURE") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/test262/test");
        let mut files = Vec::new();
        walk(&root.join("language"), &mut files);
        walk(&root.join("built-ins"), &mut files);
        let (mut panics, mut bad) = (Vec::new(), 0usize);
        for p in &files {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            if text.contains("flags: [module]") || text.contains("flags: [raw, module]") {
                continue;
            }
            let src = Source { text: &text, file: "t.js" };
            let new = std::panic::catch_unwind(|| Compiler::compile_script(&src, CodeKind::Script, None, false, DebugInfo::Omit, EvalCaller::default(), None));
            match new {
                Err(_) => panics.push(p.clone()),
                Ok(Ok(unit)) => bad += unit.functions.iter().flat_map(|f| f.code.insns.iter()).filter(|w| w.check().is_err()).count(),
                Ok(Err(_)) => {}
            }
        }
        println!("{} files, {} panics, {bad} bad words", files.len(), panics.len());
        for p in panics.iter().take(30) {
            println!("  {}", p.display());
        }
        assert!(panics.is_empty() && bad == 0);
    }
}
