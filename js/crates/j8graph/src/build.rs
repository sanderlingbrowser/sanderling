use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use j8bytecode::{Constant, Insn, LiteralValue, Op as Bc};
use j8executor::{CallSeen, Executor, JitFunction as Function, TypeHistory, WasmJitFunction};
use j8framework::{BinaryOp, CompareOp, FuncId, Layout, Lazy, ShapeKey, ValueBits};

use crate::cfg::{Bits, Cfg};
use crate::unit::Unit;
use crate::wasm::Wasm;
use j8ir::{ARGS_WORDS, CONTEXT_TAG, Kind, OBJECT_TAG, STRING_TAG, Shared as Ctx};
use j8ir::{B, Cond, FloatOp, Frame, FrameState, Fs, Graph, Helper, IntOp, Op, Rep, Slot, Store, V, VirtualObject};

pub type Hints = BTreeMap<(u32, u32), u8>;

pub const HINT_FLOAT: u8 = 1;

pub const HINT_GENERIC: u8 = 2;

pub const HINT_NO_INLINE: u8 = 4;

const INLINE_DEPTH: usize = 4;

const INLINE_SIZE: usize = 80;

const LOAD_WORD: u8 = 0;
const LOAD_PTR: u8 = 1;
const LOAD_RAW: u8 = 2;

const RECURSIVE_INLINE: usize = 2;

const RESTARTS: usize = 12;

/// The round after which a loop's register that needs another type becomes a word at once.
const SETTLE: usize = 8;

pub struct Built {
    pub graph: Graph,
    pub targets: Vec<FuncId>,
    pub shapes: Vec<Option<ShapeKey>>,
    pub keep: Vec<ShapeKey>,
    pub codes: Vec<FuncId>,
}

#[derive(Clone, Copy)]
pub struct Direct {
    native: u64,
    index: u32,
    arity: u8,
    out: j8framework::FastOut,
    inline_push: bool,
}

pub fn directs_from(a: &j8framework::Scope<'_, '_>) -> Vec<Direct> {
    a.context.fast_builtins.get().iter().map(|(index, e)| Direct { native: e.native as usize as u64, index, arity: e.call.arity(), out: e.out, inline_push: e.inline_push }).collect()
}

#[derive(Debug)]
pub enum Reject {
    Unsupported,
}

#[derive(Clone)]
struct VObj {
    proto: V,
    shape: Option<ShapeKey>,
    fields: Vec<V>,
}

#[derive(Clone)]
struct Mem {
    ctx: V,
    idx: u32,
    val: V,
    dirty: bool,
}

#[derive(Clone, Default)]
pub(super) struct Heap {
    objs: Vec<(V, VObj)>,
    mem: Vec<Mem>,
    pub(super) known: Vec<Fact>,
    /// Virtual objects already materialized on this path, and what they became: a value read before its
    /// materialization still finds the real object.
    done: Vec<(V, V)>,
}

#[derive(Clone, PartialEq)]
pub(super) enum Fact {
    Shape(V, usize),
    Load(u8, V, i32, V),
    Object(V, V),
    Func(V, FuncId),
    NoProto(V),
    Distinct(V, V),
    Env(V, V),
    Global(u32, u32, V),
    /// Memory 0 is known to reach this many bytes past the value.
    Within(V, u64),
}

impl Fact {
    fn map(&self, f: impl Fn(V) -> V) -> Fact {
        match self {
            Fact::Shape(v, s) => Fact::Shape(f(*v), *s),
            Fact::Load(k, b, o, v) => Fact::Load(*k, f(*b), *o, f(*v)),
            Fact::Object(w, p) => Fact::Object(f(*w), f(*p)),
            Fact::Func(v, id) => Fact::Func(f(*v), *id),
            Fact::NoProto(v) => Fact::NoProto(f(*v)),
            Fact::Distinct(a, b) => Fact::Distinct(f(*a), f(*b)),
            Fact::Env(w, c) => Fact::Env(f(*w), f(*c)),
            Fact::Global(func, k, v) => Fact::Global(*func, *k, f(*v)),
            Fact::Within(v, reach) => Fact::Within(f(*v), *reach),
        }
    }
}

/// The registers of a frame, `r0…` (Discussion #153, 5a).
type Regs = Vec<V>;

#[derive(Clone)]
/// The registers of the whole inlined call chain, as the interpreter's value stack would hold them: each caller's
/// window, then (for an inlined construct) its `[new.target, this]`, then the running function's window from `base`.
/// A caller's values live here rather than in a snapshot, so materializing a virtual object updates them too.
pub(super) struct St {
    pub(super) r: Regs,
    pub(super) base: usize,
    pub(super) heap: Heap,
    /// The bytecode instructions that ran on the way here since the last `Op::Charge`, the one at `at` included. What an
    /// instruction costs is settled here, before anything is optimized: the interpreter charges the same.
    pub(super) owed: u32,
    /// The instruction being built.
    pub(super) at: usize,
}

/// The frame of a call the builder inlined: its state at the call, continuing after it.
pub(super) struct Caller {
    func: FuncId,
    pc: u32,
    argc: u32,
    /// Its window in `St::r`.
    base: usize,
    len: usize,
    /// Its `[new.target, this]` are just below `base`.
    construct: bool,
    parent: Option<Rc<Caller>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Region {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) peel: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Reg(usize),
    Mem(usize),
}

#[derive(Default, Clone)]
struct Widen {
    word: BTreeMap<(u32, usize, usize, Key), Rep>,
    real: BTreeSet<(u32, usize, usize, Key)>,
    flush: BTreeSet<(u32, usize, usize)>,
    unknown: BTreeSet<(u32, usize, usize)>,
    bad: Vec<((u32, usize, usize), Fact)>,
}

struct Header {
    block: B,
    phis: Vec<(Key, V)>,
    objs: Vec<(V, Vec<V>)>,
    mem: Vec<(V, u32, V)>,
    known: Vec<Fact>,
    st: St,
}

/// What a header takes from its back edges.
struct Carried {
    /// The registers with a phi.
    regs: Vec<usize>,
    /// The context slots with a phi, by the back edge's context.
    mem: Vec<(V, u32)>,
    /// The objects that stay virtual around the loop, by the header's id.
    objs: Vec<V>,
    /// The back edge's objects that stay virtual in a context slot.
    kept: Vec<V>,
}

pub(super) struct Act<'e> {
    f: Unit<'e>,
    id: FuncId,
    cfg: Rc<Cfg>,
    argc: u32,
    /// Its `[new.target, this]` are just below its window in `St::r`.
    construct: bool,
    caller: Option<Rc<Caller>>,
    depth: usize,
    inst: u32,
    regions: Vec<Region>,
    pub(super) edges: BTreeMap<(usize, u32), Vec<(B, St)>>,
    headers: BTreeMap<(usize, u32), Header>,
    rets: Vec<(B, V, St)>,
}

impl<'e> Act<'e> {
    /// The JavaScript function: only its instructions ask.
    fn js(&self) -> Function<'e> {
        match self.f {
            Unit::Js(f) => f,
            Unit::Wasm(_) => unreachable!("an instruction of JavaScript in a WebAssembly function"),
        }
    }
}

/// What the builder reads of the realm a function runs in.
#[derive(Clone, Copy)]
pub struct Realm<'e> {
    /// Where slot `i` of the global object, or of the script scope, lies in its store.
    pub paths: &'e dyn Fn(bool, usize) -> Option<j8framework::StorePath>,
    pub directs: &'e [Direct],
    /// The shape of the global object.
    pub global: Option<ShapeKey>,
}

pub(super) struct Restart;

/// What a graph is built from.
#[derive(Clone, Copy)]
enum Source<'e, 'p> {
    Js(Js<'e, 'p>),
    Wasm(&'e Wasm<'e>),
}

/// A JavaScript function and what is known of its realm.
#[derive(Clone, Copy)]
struct Js<'e, 'p> {
    exe: &'e Executor<'p>,
    hints: &'e Hints,
    root: FuncId,
    realm: Realm<'e>,
}

pub struct Builder<'e, 'p> {
    source: Source<'e, 'p>,
    pub(super) g: Graph,
    targets: Vec<FuncId>,
    shapes: Vec<Option<ShapeKey>>,
    keep: Vec<ShapeKey>,
    codes: Vec<FuncId>,
    cfgs: BTreeMap<u32, Rc<Cfg>>,
    /// The globals each function stores.
    stores: BTreeMap<u32, Rc<BTreeSet<String>>>,
    widen: Widen,
    instances: u32,
    pub(super) cur: Option<B>,
    pub(super) undef: V,
    restart: bool,
    pub(super) kind: Kind,
    log: bool,
    /// The function cannot be compiled.
    pub(super) refused: bool,
    /// A loop's register needs another type: the walk goes on, to find the others, and the graph is built again.
    again: bool,
    /// Loop registers that need another type become words.
    pub(super) settling: bool,
    /// WebAssembly's context and argument words.
    pub(super) ctx: V,
    pub(super) io: V,
    /// Its values of no type of their own.
    pub(super) soft: BTreeSet<V>,
    /// Its trap blocks, by trap code.
    /// The exits of traps, by cause and by what they charge.
    pub(super) traps: BTreeMap<(u64, u32), B>,
    /// What a trap in the block being built charges.
    pub(super) trapped: u32,
}

pub(super) type R<T> = Result<T, Reject>;

impl<'e, 'p> Builder<'e, 'p> {
    /// The graph of a JavaScript function.
    pub fn build(exe: &'e Executor<'p>, hints: &'e Hints, root: FuncId, kind: Kind, realm: Realm<'e>, log: bool) -> R<Built> {
        Self::rounds(Source::Js(Js { exe, hints, root, realm }), kind, log)
    }

    fn rounds(source: Source<'e, 'p>, kind: Kind, log: bool) -> R<Built> {
        let mut widen = Widen::default();
        for round in 0..RESTARTS {
            if log && round > 0 {
                std::eprintln!("j8jit: restart {round}");
            }
            let mut b = Builder {
                source,
                g: Graph::default(),
                targets: Vec::new(),
                shapes: Vec::new(),
                keep: Vec::new(),
                codes: Vec::new(),
                cfgs: BTreeMap::new(),
                stores: BTreeMap::new(),
                widen,
                instances: 0,
                cur: None,
                undef: 0,
                restart: false,
                kind,
                log,
                refused: false,
                again: false,
                settling: round >= SETTLE,
                ctx: 0,
                io: 0,
                soft: BTreeSet::new(),
                traps: BTreeMap::new(),
                trapped: 0,
            };
            let run = match source {
                Source::Js(js) => b.run(js),
                Source::Wasm(f) => b.run_wasm(f),
            };
            if let Err(e) = run {
                if log {
                    std::eprintln!("j8jit: rejected {e:?}");
                }
                return Err(e);
            }
            if !b.restart && !b.again {
                j8ir::simplify(&mut b.g);
                return Ok(Built { graph: b.g, targets: b.targets, shapes: b.shapes, keep: b.keep, codes: b.codes });
            }
            widen = b.widen;
        }
        Err(Reject::Unsupported)
    }

    fn js(&self) -> Js<'e, 'p> {
        match self.source {
            Source::Js(js) => js,
            Source::Wasm(_) => unreachable!("an instruction of JavaScript in a WebAssembly function"),
        }
    }

    fn is_wasm(&self) -> bool {
        matches!(self.source, Source::Wasm(_))
    }

    pub(super) fn cfg(&mut self, f: Unit<'_>) -> Rc<Cfg> {
        self.cfgs.entry(f.id().0).or_insert_with(|| Rc::new(Cfg::new(f))).clone()
    }

    /// What deoptimizations taught about the instruction at `pc` of `f` and what its type history (Discussion
    /// #153, 6a) says: strings, BigInts and other values make it generic, non-int32 numbers and overflows make it
    /// float.
    fn hint(&self, f: FuncId, pc: usize) -> u8 {
        let learned = self.js().hints.get(&(f.0, u32::try_from(pc).unwrap_or(u32::MAX))).copied().unwrap_or(0);
        let seen = self.js().exe.jit_function(f).types(pc);
        let generic = if seen & (TypeHistory::STRING | TypeHistory::BIGINT | TypeHistory::OTHER) != 0 { HINT_GENERIC } else { 0 };
        let float = if seen & (TypeHistory::F64 | TypeHistory::OVERFLOW) != 0 { HINT_FLOAT } else { 0 };
        learned | generic | float
    }

    pub(super) fn emit(&mut self, op: Op, rep: Rep) -> V {
        let b = self.cur.expect("emitting into a live block");
        self.g.push(b, op, rep)
    }

    fn word(&mut self, w: u64) -> V {
        self.emit(Op::Word(w), Rep::Word)
    }

    fn int(&mut self, i: i32) -> V {
        self.emit(Op::I32(i), Rep::I32)
    }

    fn const_int(&self, v: V) -> Option<i32> {
        match self.g.op(v) {
            Op::I32(i) => Some(*i),
            _ => None,
        }
    }

    fn const_word(&self, v: V) -> Option<u64> {
        match self.g.op(v) {
            Op::Word(w) => Some(*w),
            _ => None,
        }
    }

    pub(super) fn emit_before_end(&mut self, b: B, op: Op, rep: Rep) -> V {
        let v = u32::try_from(self.g.insts.len()).unwrap_or(u32::MAX);
        self.g.insts.push(j8ir::Inst { op, rep, block: b });
        let blk = &mut self.g.blocks[b as usize];
        let at = blk.insts.len().saturating_sub(1);
        blk.insts.insert(at, v);
        v
    }

    fn run(&mut self, js: Js<'e, 'p>) -> R<()> {
        let entry = self.g.add_block();
        self.cur = Some(entry);
        self.undef = self.word(ValueBits::UNDEFINED);
        let f = js.exe.jit_function(js.root);
        let cfg = self.cfg(Unit::Js(f));
        if !cfg.ok {
            return Err(Reject::Unsupported);
        }
        let n = cfg.regs;
        self.g.entry_regs = n;
        let at = |i: usize| u32::try_from(i).unwrap_or(0);
        let mut regs = Vec::with_capacity(n);
        let argc;
        let mut construct = None;
        let regions;
        let start_pc;
        match self.kind {
            Kind::Enter | Kind::Osr(_) => {
                for i in 0..n {
                    regs.push(self.emit(Op::Param(at(i)), Rep::Word));
                }
                let nt = self.emit(Op::Param(at(n)), Rep::Word);
                let this = self.emit(Op::Param(at(n + 1)), Rep::Word);
                argc = u32::MAX;
                if f.constructs() || f.class_constructor() {
                    construct = Some((nt, this));
                }
                match self.kind {
                    Kind::Osr(j) => {
                        let (h, _) = cfg.loop_at(j).ok_or(Reject::Unsupported)?;
                        regions = Self::osr_regions(&cfg, h, f.len().saturating_sub(1));
                        start_pc = h;
                    }
                    _ => {
                        regions = vec![Region { start: 0, end: f.len().saturating_sub(1), peel: None }];
                        start_pc = 0;
                    }
                }
            }
            Kind::Native(k) => {
                regs.push(self.emit(Op::Callee, Rep::Word));
                for i in 0..=k {
                    regs.push(self.emit(Op::Param(at(i)), Rep::Word));
                }
                regs.resize(n, self.undef);
                argc = at(k);
                regions = vec![Region { start: 0, end: f.len().saturating_sub(1), peel: None }];
                start_pc = 0;
            }
        }
        let (r, base) = match construct {
            Some((nt, this)) => ([nt, this].into_iter().chain(regs).collect(), 2),
            None => (regs, 0),
        };
        let st = St { r, base, heap: Heap::default(), owed: 0, at: usize::MAX };
        let mut act = self.activation(Unit::Js(f), argc, construct.is_some(), None, 0, regions);
        if let Kind::Native(_) = self.kind {
            let fs = self.state(&act, &st, 0);
            self.emit(Op::Enter(fs), Rep::None);
            self.emit(Op::Poll(fs), Rep::None);
        }
        let from = self.jump(u32::MAX);
        let key = (0, cfg.block_of[start_pc]);
        act.edges.entry(key).or_default().push((from, st));
        let _ = self.walk(&mut act);
        Ok(())
    }

    pub(super) fn jump(&mut self, b: B) -> B {
        let from = self.cur.expect("a live block");
        self.g.push(from, Op::Jump(b), Rep::None);
        self.cur = None;
        from
    }

    fn osr_regions(cfg: &Cfg, h: usize, last: usize) -> Vec<Region> {
        let loops = cfg.enclosing(h);
        let mut out = Vec::new();
        let mut prev_end = None;
        for (lh, lj) in loops {
            match prev_end {
                None => out.push(Region { start: lh, end: lj, peel: Some(lh) }),
                Some(e) => out.push(Region { start: e + 1, end: lj, peel: Some(lh) }),
            }
            out.push(Region { start: lh, end: lj, peel: None });
            prev_end = Some(lj);
        }
        if let Some(e) = prev_end
            && e < last
        {
            out.push(Region { start: e + 1, end: last, peel: None });
        }
        out
    }

    pub(super) fn activation(&mut self, f: Unit<'e>, argc: u32, construct: bool, caller: Option<Rc<Caller>>, depth: usize, regions: Vec<Region>) -> Act<'e> {
        let cfg = self.cfg(f);
        self.instances += 1;
        Act { f, id: f.id(), cfg, argc, construct, caller, depth, inst: self.instances, regions, edges: BTreeMap::new(), headers: BTreeMap::new(), rets: Vec::new() }
    }

    pub(super) fn walk(&mut self, act: &mut Act<'e>) -> Result<(), Restart> {
        for ri in 0..act.regions.len() {
            let reg = act.regions[ri];
            let first = act.cfg.block_of[reg.start];
            let last = act.cfg.block_of[reg.end];
            for bb in first..=last {
                let Some(edges) = act.edges.remove(&(ri, bb)) else { continue };
                let start = act.cfg.starts[bb as usize];
                let header = act.cfg.loops.iter().any(|&(h, j)| h == start && reg.start <= j && j <= reg.end && reg.peel != Some(h));
                let st = self.enter_block(act, ri, bb, edges, header);
                let Some(mut st) = st else { continue };
                if header && let Unit::Wasm(f) = act.f {
                    let live = act.cfg.live[start].clone();
                    if self.wasm_poll(f, &mut st, &live).is_err() {
                        self.refused = true;
                        return Err(Restart);
                    }
                }
                self.block(act, ri, bb, st)?;
                if self.restart {
                    return Err(Restart);
                }
            }
        }
        Ok(())
    }

    fn enter_block(&mut self, act: &mut Act<'e>, ri: usize, bb: u32, edges: Vec<(B, St)>, header: bool) -> Option<St> {
        let b = self.g.add_block();
        for (p, _) in &edges {
            self.retarget(*p, b);
        }
        self.g.blocks[b as usize].preds = edges.iter().map(|(p, _)| *p).collect();
        let start = act.cfg.starts[bb as usize];
        let live = act.cfg.live[start].clone();
        let st = self.merge(act, ri, bb, b, &edges, &live, header);
        self.cur = Some(b);
        if header {
            self.g.blocks[b as usize].loop_header = true;
        }
        Some(st)
    }

    fn retarget(&mut self, p: B, b: B) {
        if let Some(&last) = self.g.blocks[p as usize].insts.last()
            && let Op::Jump(t) = &mut self.g.insts[last as usize].op
        {
            *t = b;
        }
    }

    fn join(a: Rep, b: Rep) -> Rep {
        match (a, b) {
            (x, y) if x == y => x,
            (Rep::I32, Rep::F64) | (Rep::F64, Rep::I32) => Rep::F64,
            _ => Rep::Word,
        }
    }

    fn convert_at(&mut self, p: B, v: V, rep: Rep) -> V {
        if self.is_wasm() {
            return self.wasm_convert(p, v, rep);
        }
        let have = self.g.rep(v);
        if have == rep {
            return v;
        }
        match (have, rep) {
            (Rep::I32, Rep::F64) => self.emit_before_end(p, Op::IntToFloat(v), Rep::F64),
            (Rep::I32, Rep::Word) => self.emit_before_end(p, Op::BoxInt(v), Rep::Word),
            (Rep::F64, Rep::Word) => self.emit_before_end(p, Op::BoxFloat(v), Rep::Word),
            (Rep::Bool, Rep::Word) => self.emit_before_end(p, Op::BoxBool(v), Rep::Word),
            (Rep::Ptr, Rep::Word) => self.emit_before_end(p, Op::BoxPtr(v, OBJECT_TAG), Rep::Word),
            (Rep::Ctx, Rep::Word) => self.emit_before_end(p, Op::BoxPtr(v, CONTEXT_TAG), Rep::Word),
            _ => unreachable!("join gives a representation every input converts to ({have:?} ⇒ {rep:?})"),
        }
    }

    fn materialize(&mut self, st: &mut St, id: V, p: Option<B>) -> V {
        let Some(pos) = st.heap.objs.iter().position(|(v, _)| *v == id) else {
            return st.heap.done.iter().find(|(v, _)| *v == id).map_or(id, |(_, r)| *r);
        };
        let (_, o) = st.heap.objs.remove(pos);
        let mut fields = Vec::with_capacity(o.fields.len() + 1);
        fields.push(o.proto);
        for f in &o.fields {
            let r = self.materialize(st, *f, p);
            let w = match p {
                Some(p) => self.convert_at(p, r, Rep::Word),
                None => self.word_of(r),
            };
            fields.push(w);
        }
        let k = u32::try_from(self.shapes.len()).unwrap_or(0);
        self.shapes.push(o.shape);
        let op = Op::Call(Helper::Alloc(k), fields, None);
        let real = match p {
            Some(p) => self.emit_before_end(p, op, Rep::Ptr),
            None => self.emit(op, Rep::Ptr),
        };
        Self::replace(st, id, real);
        st.heap.done.push((id, real));
        real
    }

    fn replace(st: &mut St, from: V, to: V) {
        let r = &mut st.r;
        for v in r.iter_mut() {
            if *v == from {
                *v = to;
            }
        }
        for (_, o) in &mut st.heap.objs {
            if o.proto == from {
                o.proto = to;
            }
            for f in &mut o.fields {
                if *f == from {
                    *f = to;
                }
            }
        }
        for m in &mut st.heap.mem {
            if m.val == from {
                m.val = to;
            }
            if m.ctx == from {
                m.ctx = to;
            }
        }
    }

    fn is_virtual(st: &St, v: V) -> bool {
        st.heap.objs.iter().any(|(id, _)| *id == v)
    }

    fn vobj(st: &St, v: V) -> Option<&VObj> {
        st.heap.objs.iter().find(|(id, _)| *id == v).map(|(_, o)| o)
    }

    /// Allocates the virtual objects that fields of an object virtual on every edge would bring into a phi: a phi takes
    /// values, and a virtual object has none. Whether there was one.
    fn materialize_joined_fields(&mut self, edges: &mut [(B, St)], header: bool) -> bool {
        let ids: Vec<V> = edges[0].1.heap.objs.iter().map(|(id, _)| *id).filter(|&id| edges.iter().all(|(_, s)| Self::is_virtual(s, id))).collect();
        for id in ids {
            let parts: Vec<Vec<V>> = edges.iter().map(|(_, s)| Self::vobj(s, id).map_or_else(Vec::new, |o| core::iter::once(o.proto).chain(o.fields.iter().copied()).collect())).collect();
            for i in 0..parts[0].len() {
                let vals: Vec<V> = parts.iter().map(|x| x.get(i).copied().unwrap_or(parts[0][i])).collect();
                if !header && vals.iter().all(|v| *v == vals[0]) {
                    continue;
                }
                if let Some(j) = (0..edges.len()).find(|&j| Self::is_virtual(&edges[j].1, vals[j])) {
                    let (p, s) = &mut edges[j];
                    self.materialize(s, vals[j], Some(*p));
                    return true;
                }
            }
        }
        false
    }

    /// Allocates the virtual objects the back edge `b` would bring into a phi of the header `h`. False when one of them is
    /// itself carried around the loop as a virtual object (`map`: the header's and the back edge's): it can't be both.
    fn materialize_carried(&mut self, st: &mut St, h: &Carried, map: &[(V, V)], b: B) -> bool {
        loop {
            let mut into: Vec<V> = h.regs.iter().map(|&i| st.r[i]).collect();
            into.extend(st.heap.mem.iter().filter(|m| m.dirty || h.mem.contains(&(m.ctx, m.idx))).map(|m| m.val).filter(|v| !h.kept.contains(v)));
            for (_, y) in map.iter().filter(|(x, _)| h.objs.contains(x)) {
                if let Some(o) = Self::vobj(st, *y) {
                    into.push(o.proto);
                    into.extend(o.fields.iter().copied());
                }
            }
            let Some(v) = into.into_iter().find(|&v| Self::is_virtual(st, v)) else { return true };
            if map.iter().any(|(_, y)| *y == v) {
                return false;
            }
            self.materialize(st, v, Some(b));
        }
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of a merge")]
    fn merge(&mut self, act: &mut Act<'e>, ri: usize, bb: u32, b: B, edges: &[(B, St)], live: &Bits, header: bool) -> St {
        let cfg = act.cfg.clone();
        let n = cfg.regs;
        let mut edges: Vec<(B, St)> = edges.to_vec();
        // A header owes nothing: its back edges have paid for the iteration.
        let keep = if header { 0 } else { edges.iter().map(|(_, s)| s.owed).min().unwrap_or(0) };
        for (p, s) in &mut edges {
            self.settle(*p, s, keep);
        }
        let hkey = |k: Key| (act.inst, ri, bb as usize, k);
        // The callers' registers are all kept: their liveness is not known here.
        let base = edges[0].1.base;
        let slots: Vec<Key> = (0..base).chain((0..n).filter(|&i| live.get(i)).map(|i| base + i)).map(Key::Reg).collect();
        let slot_val = |st: &St, k: Key| match k {
            Key::Reg(i) => st.r[i],
            Key::Mem(_) => unreachable!("memory is merged below"),
        };
        loop {
            let mut changed = false;
            for &k in &slots {
                let vals: Vec<V> = edges.iter().map(|(_, s)| slot_val(s, k)).collect();
                let virt: Vec<bool> = edges.iter().zip(&vals).map(|((_, s), v)| Self::is_virtual(s, *v)).collect();
                let all_same = vals.iter().all(|v| *v == vals[0]);
                let any_virt = virt.iter().any(|x| *x);
                let force = header && self.widen.real.contains(&hkey(k));
                if any_virt && (!all_same || force || (edges.len() > 1 && !virt.iter().all(|x| *x))) {
                    for (j, (p, s)) in edges.iter_mut().enumerate() {
                        if virt[j] {
                            self.materialize(s, vals[j], Some(*p));
                            changed = true;
                        }
                    }
                }
            }
            changed |= self.materialize_joined_fields(&mut edges, header);
            if !changed {
                break;
            }
        }
        let mut out = edges[0].1.clone();
        out.r.iter_mut().for_each(|v| *v = self.undef);
        let mut phis = Vec::new();
        for &k in &slots {
            let vals: Vec<V> = edges.iter().map(|(_, s)| slot_val(s, k)).collect();
            let merged = if (!header && vals.iter().all(|v| *v == vals[0])) || (header && Self::is_virtual(&edges[0].1, vals[0]) && edges.len() == 1) {
                vals[0]
            } else {
                let widened = if header { self.widen.word.get(&hkey(k)).copied() } else { None };
                let rep = if self.is_wasm() {
                    self.wasm_rep(&vals, widened)
                } else {
                    match vals.iter().map(|v| self.g.rep(*v)).chain(widened).reduce(Self::join) {
                        None | Some(Rep::Bool) => Rep::Word,
                        Some(rep) => rep,
                    }
                };
                let inputs: Vec<V> = edges.iter().zip(&vals).map(|((p, _), v)| self.convert_at(*p, *v, rep)).collect();
                let phi = self.g.push_phi(b, inputs, rep);
                if self.is_wasm() && !header {
                    self.wasm_phi(phi, &vals);
                }
                phis.push((k, phi));
                phi
            };
            match k {
                Key::Reg(i) => out.r[i] = merged,
                Key::Mem(_) => {}
            }
        }
        let ids: Vec<V> = out.heap.objs.iter().map(|(id, _)| *id).filter(|id| Self::reachable(&out, *id)).collect();
        out.heap.objs.retain(|(id, _)| ids.contains(id));
        let mut hobjs = Vec::new();
        for id in ids {
            let Some(first) = Self::vobj(&edges[0].1, id).cloned() else { continue };
            let mut fields = Vec::new();
            for (fi, f0) in first.fields.iter().enumerate() {
                let vals: Vec<V> = edges.iter().map(|(_, s)| Self::vobj(s, id).and_then(|o| o.fields.get(fi).copied()).unwrap_or(*f0)).collect();
                if !header && vals.iter().all(|v| *v == vals[0]) {
                    fields.push(vals[0]);
                    continue;
                }
                let rep = vals.iter().map(|v| self.g.rep(*v)).reduce(Self::join).unwrap_or(Rep::Word);
                let rep = if rep == Rep::Bool { Rep::Word } else { rep };
                let inputs: Vec<V> = edges.iter().zip(&vals).map(|((p, _), v)| self.convert_at(*p, *v, rep)).collect();
                fields.push(self.g.push_phi(b, inputs, rep));
            }
            let protos: Vec<V> = edges.iter().map(|(_, s)| Self::vobj(s, id).map_or(first.proto, |o| o.proto)).collect();
            let proto = if !header && protos.iter().all(|v| *v == protos[0]) { protos[0] } else { self.g.push_phi(b, protos, Rep::Ptr) };
            if header {
                hobjs.push((id, core::iter::once(proto).chain(fields.iter().copied()).collect()));
            }
            if let Some((_, o)) = out.heap.objs.iter_mut().find(|(v, _)| *v == id) {
                o.fields = fields;
                o.proto = proto;
            }
        }
        let flush = header && self.widen.flush.contains(&(act.inst, ri, bb as usize));
        let mut mem = Vec::new();
        let mut hmem = Vec::new();
        let remap: Vec<(V, V)> = phis.iter().filter(|&(k, _phi)| matches!(k, Key::Reg(_))).map(|(k, phi)| (slot_val(&edges[0].1, *k), *phi)).collect();
        let rekey = |c: V| remap.iter().find(|(from, _)| *from == c).map_or(c, |(_, to)| *to);
        if !flush {
            for (mi, m) in edges[0].1.heap.mem.clone().iter().enumerate() {
                let vals: Option<Vec<(V, bool)>> = edges.iter().map(|(_, s)| s.heap.mem.iter().find(|x| x.ctx == m.ctx && x.idx == m.idx).map(|x| (x.val, x.dirty))).collect();
                let Some(vals) = vals else { continue };
                let dirty = vals.iter().any(|(_, d)| *d);
                let keep_virtual = header && edges.len() == 1 && Self::is_virtual(&edges[0].1, vals[0].0) && !self.widen.real.contains(&hkey(Key::Mem(mi)));
                let val = if keep_virtual || (!header && vals.iter().all(|(v, _)| *v == vals[0].0)) {
                    vals[0].0
                } else {
                    let rep = vals.iter().map(|(v, _)| self.g.rep(*v)).reduce(Self::join).unwrap_or(Rep::Word);
                    let mut rep = if rep == Rep::Bool { Rep::Word } else { rep };
                    if header && let Some(w) = self.widen.word.get(&hkey(Key::Mem(mem.len()))) {
                        rep = Self::join(rep, *w);
                    }
                    if vals.iter().any(|(v, _)| edges.iter().any(|(_, s)| Self::is_virtual(s, *v))) {
                        for (p, s) in &mut edges {
                            let x = s.heap.mem.iter().find(|x| x.ctx == m.ctx && x.idx == m.idx).map(|x| x.val);
                            if let Some(x) = x
                                && Self::is_virtual(s, x)
                            {
                                self.materialize(s, x, Some(*p));
                            }
                        }
                        rep = Rep::Word;
                    }
                    let inputs: Vec<V> = edges
                        .iter()
                        .map(|(p, s)| {
                            let x = s.heap.mem.iter().find(|x| x.ctx == m.ctx && x.idx == m.idx).map_or(self.undef, |x| x.val);
                            (*p, x)
                        })
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|(p, x)| self.convert_at(p, x, rep))
                        .collect();
                    let phi = self.g.push_phi(b, inputs, rep);
                    if header {
                        hmem.push((rekey(m.ctx), m.idx, phi));
                    }
                    phi
                };
                mem.push(Mem { ctx: rekey(m.ctx), idx: m.idx, val, dirty });
            }
        }
        for (p, s) in &mut edges {
            for m in s.heap.mem.clone() {
                if m.dirty && !mem.iter().any(|x| x.ctx == m.ctx && x.idx == m.idx) {
                    self.write_back(s, &m, Some(*p));
                }
            }
        }
        out.heap.mem = mem;
        let mut known: Vec<Fact> = edges[0].1.heap.known.clone();
        known.retain(|f| edges.iter().all(|(_, s)| s.heap.known.contains(f)));
        if header && (self.is_wasm() || self.widen.unknown.contains(&(act.inst, ri, bb as usize))) {
            known.clear();
        }
        if header {
            let hk = (act.inst, ri, bb as usize);
            let mut into: Vec<(V, V)> = Vec::new();
            for &i in &self.g.blocks[b as usize].insts.clone() {
                if let Op::Phi(ins) = self.g.op(i)
                    && let Some(&x) = ins.first()
                {
                    into.push((x, i));
                }
            }
            let sub = |v: V| into.iter().find(|(x, _)| *x == v).map_or(v, |(_, phi)| *phi);
            let extra: Vec<Fact> = known
                .iter()
                .filter_map(|f| {
                    let g = match f {
                        Fact::Load(k, b, o, v) => Fact::Load(*k, sub(*b), *o, *v),
                        Fact::Object(w, p) => Fact::Object(sub(*w), *p),
                        Fact::Env(w, c) => Fact::Env(sub(*w), *c),
                        f => f.map(sub),
                    };
                    (g != *f).then_some(g)
                })
                .collect();
            known.extend(extra);
            known.retain(|f| !self.widen.bad.iter().any(|(k, b)| *k == hk && b == f));
        }
        out.heap.known = known.clone();
        // Values read before a join are not used after it.
        out.heap.done.clear();
        if header {
            if edges.len() == 1 && !self.is_wasm() {
                let pc = act.cfg.starts[bb as usize];
                let fs = self.state(act, &edges[0].1, pc);
                self.g.preheaders.push((b, edges[0].0, fs));
            }
            act.headers.insert((ri, bb), Header { block: b, phis, objs: hobjs, mem: hmem, known, st: out.clone() });
        }
        out
    }

    fn reachable(st: &St, id: V) -> bool {
        let r = &st.r;
        r.contains(&id) || st.heap.objs.iter().any(|(o, x)| *o != id && (x.fields.contains(&id) || x.proto == id)) || st.heap.mem.iter().any(|m| m.val == id)
    }

    fn write_back(&mut self, st: &mut St, m: &Mem, p: Option<B>) {
        let val = self.materialize(st, m.val, p);
        let (cell, w) = match p {
            Some(p) => {
                let w = self.convert_at(p, val, Rep::Word);
                (self.emit_before_end(p, Op::ContextCell(m.ctx, m.idx), Rep::Ptr), w)
            }
            None => {
                let w = self.word_of(val);
                (self.emit(Op::ContextCell(m.ctx, m.idx), Rep::Ptr), w)
            }
        };
        let op = Op::StoreCell(cell, 0, w);
        match p {
            Some(p) => self.emit_before_end(p, op, Rep::None),
            None => self.emit(op, Rep::None),
        };
        if let Some(x) = st.heap.mem.iter_mut().find(|x| x.ctx == m.ctx && x.idx == m.idx) {
            x.dirty = false;
        }
    }

    fn flush(&mut self, st: &mut St) {
        for m in st.heap.mem.clone() {
            if m.dirty {
                self.write_back(st, &m, None);
            }
        }
    }

    fn forget(st: &mut St) {
        st.heap.mem.retain(|m| m.dirty);
        st.heap.known.clear();
    }

    fn stored(st: &mut St) {
        st.heap.known.retain(|f| !matches!(f, Fact::Load(LOAD_WORD, ..)));
    }

    fn shape_check(&mut self, act: &Act<'e>, st: &mut St, p: V, shape: Option<ShapeKey>, pc: usize) {
        let addr = shape.as_ref().map_or(0, |s| s.id());
        if st.heap.known.contains(&Fact::Shape(p, addr)) {
            return;
        }
        self.keep(shape);
        let fs = self.state(act, st, pc);
        self.emit(Op::CheckShape(p, shape, fs), Rep::None);
        st.heap.known.push(Fact::Shape(p, addr));
    }

    fn load(&mut self, st: &mut St, kind: u8, base: V, off: i32) -> V {
        if let Some(Fact::Load(.., v)) = st.heap.known.iter().find(|f| matches!(f, Fact::Load(k, b, o, _) if *k == kind && *b == base && *o == off)) {
            return *v;
        }
        let (op, rep) = match kind {
            LOAD_WORD => (Op::LoadWord(base, off), Rep::Word),
            LOAD_PTR => (Op::LoadPtr(base, off), Rep::Ptr),
            _ => (Op::LoadRaw(base, off), Rep::Ctx),
        };
        let v = self.emit(op, rep);
        st.heap.known.push(Fact::Load(kind, base, off, v));
        v
    }

    fn word_of(&mut self, v: V) -> V {
        match self.g.rep(v) {
            Rep::Word => v,
            Rep::I32 => self.emit(Op::BoxInt(v), Rep::Word),
            Rep::F64 => self.emit(Op::BoxFloat(v), Rep::Word),
            Rep::Bool => self.emit(Op::BoxBool(v), Rep::Word),
            Rep::Ptr => self.emit(Op::BoxPtr(v, OBJECT_TAG), Rep::Word),
            Rep::Ctx => self.emit(Op::BoxPtr(v, CONTEXT_TAG), Rep::Word),
            Rep::None => self.undef,
            Rep::I64 | Rep::F32 => unreachable!("a number only WebAssembly has"),
        }
    }

    fn real(&mut self, st: &mut St, v: V) -> V {
        let v = self.materialize(st, v, None);
        self.word_of(v)
    }

    fn state(&mut self, act: &Act<'e>, st: &St, pc: usize) -> Fs {
        let mut objects: Vec<VirtualObject> = Vec::new();
        let mut ids: Vec<V> = Vec::new();
        let mut frames = Vec::new();
        let mut chain = Vec::new();
        let mut c = act.caller.clone();
        while let Some(x) = c {
            c = x.parent.clone();
            chain.push(x);
        }
        chain.reverse();
        for c in &chain {
            let construct = c.construct.then(|| (st.r[c.base - 2], st.r[c.base - 1]));
            frames.push(self.frame(st, &mut objects, &mut ids, c.func, c.pc, c.argc, &st.r[c.base..c.base + c.len], construct));
        }
        let construct = Self::construct_of(act, st);
        frames.push(self.frame(st, &mut objects, &mut ids, act.id, u32::try_from(pc).unwrap_or(0), act.argc, &st.r[st.base..], construct));
        let mut writes = Vec::new();
        for m in &st.heap.mem {
            if m.dirty {
                let s = self.slot(st, &mut objects, &mut ids, m.val);
                writes.push((m.ctx, m.idx, s));
            }
        }
        // An instruction that is to run again is charged when it does.
        let owed = st.owed.saturating_sub(u32::from(pc == st.at));
        self.g.add_state(FrameState { frames, objects, writes, owed })
    }

    /// Charges what `st` owes above `keep`, at the end of the block `b`.
    fn settle(&mut self, b: B, st: &mut St, keep: u32) {
        if st.owed > keep {
            self.emit_before_end(b, Op::Charge(st.owed - keep), Rep::None);
            st.owed = keep;
        }
    }

    /// Charges everything `st` owes, here.
    pub(super) fn charge(&mut self, st: &mut St) {
        if st.owed > 0 {
            self.emit(Op::Charge(st.owed), Rep::None);
            st.owed = 0;
        }
    }

    #[expect(clippy::too_many_arguments, reason = "a frame's parts")]
    fn frame(&mut self, st: &St, objects: &mut Vec<VirtualObject>, ids: &mut Vec<V>, func: FuncId, pc: u32, argc: u32, r: &[V], construct: Option<(V, V)>) -> Frame {
        let regs = r.iter().map(|v| self.slot(st, objects, ids, *v)).collect();
        let construct = construct.map(|(n, t)| (self.slot(st, objects, ids, n), self.slot(st, objects, ids, t)));
        Frame { func, pc, regs, argc, construct }
    }

    #[expect(clippy::self_only_used_in_recursion, reason = "a step of the builder as its callers are")]
    fn slot(&mut self, st: &St, objects: &mut Vec<VirtualObject>, ids: &mut Vec<V>, v: V) -> Slot {
        let Some(o) = Self::vobj(st, v).cloned() else { return Slot::Value(v) };
        if let Some(i) = ids.iter().position(|x| *x == v) {
            return Slot::Virtual(u32::try_from(i).unwrap_or(0));
        }
        let i = objects.len();
        ids.push(v);
        objects.push(VirtualObject { proto: o.proto, shape: o.shape, fields: Vec::new() });
        let fields = o.fields.iter().map(|f| self.slot(st, objects, ids, *f)).collect();
        objects[i].fields = fields;
        Slot::Virtual(u32::try_from(i).unwrap_or(0))
    }

    fn block(&mut self, act: &mut Act<'e>, ri: usize, bb: u32, mut st: St) -> Result<(), Restart> {
        let cfg = act.cfg.clone();
        let reg = act.regions[ri];
        let start = cfg.starts[bb as usize];
        let end = cfg.starts.get(bb as usize + 1).copied().unwrap_or(act.f.len());
        // The traps of a block share an exit for each cause, which charges the whole block: never less than what ran.
        self.trapped = st.owed.saturating_add(u32::try_from(end - start).unwrap_or(u32::MAX));
        for pc in start..end {
            if self.cur.is_none() {
                return Ok(());
            }
            let w = act.f.insn(pc);
            st.at = pc;
            st.owed += 1;
            let flow = match act.f {
                Unit::Js(_) => self.insn(act, &mut st, pc, w),
                Unit::Wasm(f) => self.wasm_insn(f, &mut st, pc, w),
            };
            match flow {
                Ok(Flow::Next) => {}
                Ok(Flow::Jump(t)) => {
                    self.edge(act, ri, &reg, pc, t, st, self.is_wasm() && t <= pc);
                    return Ok(());
                }
                Ok(Flow::Switch(x, runs)) => {
                    if self.wasm_switch(act, ri, &reg, pc, x, &runs, &st).is_err() {
                        self.refused = true;
                        return Err(Restart);
                    }
                    return Ok(());
                }
                Ok(Flow::Branch(cond, t, on_true)) => {
                    let b = self.cur.expect("a live block");
                    let (bt, bf) = (self.g.add_block(), self.g.add_block());
                    let op = if on_true { Op::Branch(cond, bt, bf) } else { Op::Branch(cond, bf, bt) };
                    self.g.push(b, op, Rep::None);
                    for side in [bt, bf] {
                        self.g.blocks[side as usize].preds.push(b);
                        self.g.push(side, Op::Jump(u32::MAX), Rep::None);
                    }
                    self.cur = None;
                    self.edge_from(act, ri, &reg, bt, t, st.clone(), self.is_wasm() && t <= pc);
                    self.edge_from(act, ri, &reg, bf, pc + 1, st, false);
                    return Ok(());
                }
                Ok(Flow::Loop(t)) => {
                    self.edge(act, ri, &reg, pc, t, st, true);
                    return Ok(());
                }
                Ok(Flow::LoopIf(cond, t)) => {
                    let b = self.cur.expect("a live block");
                    let (bt, bf) = (self.g.add_block(), self.g.add_block());
                    self.g.push(b, Op::Branch(cond, bt, bf), Rep::None);
                    let mut again = st.clone();
                    self.g.push(bt, Op::Charge(core::mem::take(&mut again.owed)), Rep::None);
                    let fs = self.state(act, &again, t);
                    self.g.push(bt, Op::Poll(fs), Rep::None);
                    for side in [bt, bf] {
                        self.g.blocks[side as usize].preds.push(b);
                        self.g.push(side, Op::Jump(u32::MAX), Rep::None);
                    }
                    self.cur = None;
                    self.edge_from(act, ri, &reg, bt, t, again, true);
                    self.edge_from(act, ri, &reg, bf, pc + 1, st, false);
                    return Ok(());
                }
                Ok(Flow::End) => return Ok(()),
                Err(Reject::Unsupported) => {
                    self.refused |= self.is_wasm();
                    if self.restart || self.refused {
                        return Err(Restart);
                    }
                    let fs = self.state(act, &st, pc);
                    self.emit(Op::Deopt(fs), Rep::None);
                    self.cur = None;
                    return Ok(());
                }
            }
            if self.restart {
                return Err(Restart);
            }
        }
        if self.cur.is_some() {
            self.edge(act, ri, &reg, end - 1, end, st, false);
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "an edge's parts")]
    pub(super) fn edge(&mut self, act: &mut Act<'e>, ri: usize, reg: &Region, _pc: usize, t: usize, st: St, back: bool) {
        let b = self.cur.expect("a live block");
        self.g.push(b, Op::Jump(u32::MAX), Rep::None);
        self.cur = None;
        self.edge_from(act, ri, reg, b, t, st, back);
    }

    #[expect(clippy::too_many_arguments, reason = "an edge's parts")]
    fn edge_from(&mut self, act: &mut Act<'e>, ri: usize, reg: &Region, b: B, t: usize, st: St, back: bool) {
        let tb = act.cfg.block_of.get(t).copied().unwrap_or(u32::MAX);
        let target = if back && reg.peel == Some(t) {
            ri + 1
        } else if t >= reg.start && t <= reg.end {
            ri
        } else {
            match (ri + 1..act.regions.len()).find(|&r| act.regions[r].start <= t && t <= act.regions[r].end) {
                Some(r) => r,
                None => {
                    self.cur = Some(b);
                    self.undo_jump(b);
                    if self.is_wasm() {
                        // Only falling off the end leaves the function.
                        self.wasm_trap(0);
                        return;
                    }
                    let fs = self.state(act, &st, t);
                    self.emit_exit(b, fs);
                    return;
                }
            }
        };
        if back && target == ri {
            self.back_edge(act, ri, tb, b, st);
            return;
        }
        act.edges.entry((target, tb)).or_default().push((b, st));
    }

    fn undo_jump(&mut self, b: B) {
        if let Some(&last) = self.g.blocks[b as usize].insts.last()
            && matches!(self.g.insts[last as usize].op, Op::Jump(_))
        {
            self.g.blocks[b as usize].insts.pop();
        }
    }

    fn emit_exit(&mut self, _b: B, fs: Fs) {
        self.emit(Op::Deopt(fs), Rep::None);
        self.cur = None;
    }

    fn back_edge(&mut self, act: &mut Act<'e>, ri: usize, tb: u32, b: B, mut st: St) {
        let Some(h) = act.headers.get(&(ri, tb)) else {
            if self.log {
                std::eprintln!("j8jit: restart: no header");
            }
            self.restart = true;
            return;
        };
        let hb = h.block;
        self.settle(b, &mut st, 0);
        let h = act.headers.get(&(ri, tb)).expect("checked above");
        let cfg = act.cfg.clone();
        let key = |k: Key| (act.inst, ri, tb as usize, k);
        let mut fail = false;
        let mut map: Vec<(V, V)> = Vec::new();
        let slots: Vec<(Key, V)> = h.phis.clone();
        let hst = h.st.clone();
        let live = cfg.live[cfg.starts[tb as usize]].clone();
        let n = cfg.regs;
        let base = st.base;
        let keys: Vec<Key> = (0..base).chain((0..n).filter(|&i| live.get(i)).map(|i| base + i)).map(Key::Reg).collect();
        let get = |s: &St, k: Key| match k {
            Key::Reg(i) => s.r[i],
            Key::Mem(_) => 0,
        };
        for &k in &keys {
            let hv = get(&hst, k);
            let bv = get(&st, k);
            let hvirt = Self::vobj(&hst, hv).cloned();
            match hvirt {
                Some(ho) => match Self::vobj(&st, bv) {
                    Some(bo) if Self::same_shape(ho.shape, bo.shape) && ho.fields.len() == bo.fields.len() => match map.iter().find(|(x, _)| *x == hv) {
                        Some((_, y)) if *y != bv => {
                            self.widen.real.insert(key(k));
                            fail = true;
                        }
                        Some(_) => {}
                        None => map.push((hv, bv)),
                    },
                    _ => {
                        self.widen.real.insert(key(k));
                        fail = true;
                    }
                },
                None => if Self::is_virtual(&st, bv) {},
            }
        }
        // A context slot is keyed by the context's value: at the header a register's phi, on the back edge what the
        // register holds there (each iteration may make a new context).
        let reg_back: Vec<(V, V)> = h
            .phis
            .iter()
            .filter_map(|(k, p)| match k {
                Key::Reg(i) => Some((*p, st.r[*i])),
                Key::Mem(_) => None,
            })
            .collect();
        let cb = |c: V| reg_back.iter().find(|(p, _)| *p == c).map_or(c, |(_, v)| *v);
        for (mi, hm) in hst.heap.mem.iter().enumerate() {
            let Some(ho) = Self::vobj(&hst, hm.val).cloned() else { continue };
            let bv = st.heap.mem.iter().find(|m| m.ctx == cb(hm.ctx) && m.idx == hm.idx).map(|m| m.val);
            match bv.and_then(|bv| Self::vobj(&st, bv).map(|bo| (bv, bo.clone()))) {
                Some((bv, bo)) if Self::same_shape(ho.shape, bo.shape) && ho.fields.len() == bo.fields.len() => match map.iter().find(|(x, _)| *x == hm.val) {
                    Some((_, y)) if *y != bv => {
                        self.widen.real.insert(key(Key::Mem(mi)));
                        fail = true;
                    }
                    Some(_) => {}
                    None => map.push((hm.val, bv)),
                },
                _ => {
                    self.widen.real.insert(key(Key::Mem(mi)));
                    fail = true;
                }
            }
        }
        let h = act.headers.get(&(ri, tb)).expect("checked above");
        let back = |v: V| -> V {
            let phi_in = |p: V| -> Option<V> {
                if self.g.insts[p as usize].block != h.block {
                    return None;
                }
                if !matches!(self.g.op(p), Op::Phi(_)) {
                    return None;
                }
                h.phis
                    .iter()
                    .find(|(_, x)| *x == p)
                    .map(|(k, _)| match k {
                        Key::Reg(i) => st.r[*i],
                        Key::Mem(_) => p,
                    })
                    .or_else(|| h.mem.iter().find(|(_, _, x)| *x == p).and_then(|(c, i, _)| st.heap.mem.iter().find(|m| m.ctx == cb(*c) && m.idx == *i).map(|m| m.val)))
                    .or_else(|| {
                        let (hid, phis) = h.objs.iter().find(|(_, ph)| ph.contains(&p))?;
                        let j = phis.iter().position(|x| *x == p)?;
                        let (_, bid) = map.iter().find(|(x, _)| x == hid)?;
                        let bo = Self::vobj(&st, *bid)?;
                        Some(if j == 0 { bo.proto } else { *bo.fields.get(j - 1)? })
                    })
            };
            phi_in(v).unwrap_or(v)
        };
        let holds = |f: &Fact| -> bool {
            let g = f.map(back);
            match g {
                Fact::Object(w, p) if w == p => true,
                g => st.heap.known.contains(&g),
            }
        };
        let broken: Vec<Fact> = h.known.iter().filter(|f| !holds(f)).cloned().collect();
        if !broken.is_empty() {
            for f in broken {
                self.widen.bad.push(((act.inst, ri, tb as usize), f));
            }
            if self.log {
                for f in &h.known {
                    if !st.heap.known.contains(&f.map(back)) {
                        let d = |f: &Fact| match f {
                            Fact::Shape(v, _) => alloc::format!("Shape(v{v})"),
                            Fact::Load(k, b, o, v) => alloc::format!("Load{k}(v{b}+{o} = v{v})"),
                            Fact::Object(w, p) => alloc::format!("Object(v{w} = v{p})"),
                            Fact::Func(v, _) => alloc::format!("Func(v{v})"),
                            Fact::NoProto(v) => alloc::format!("NoProto(v{v})"),
                            Fact::Distinct(a, b) => alloc::format!("Distinct(v{a}, v{b})"),
                            Fact::Env(w, c) => alloc::format!("Env(v{w} = v{c})"),
                            Fact::Global(_, k, v) => alloc::format!("Global({k} = v{v})"),
                            Fact::Within(v, reach) => alloc::format!("Within(v{v}, {reach})"),
                        };
                        std::eprintln!("j8jit: restart: fact {} (back {})", d(f), d(&f.map(back)));
                    }
                }
            }
            fail = true;
        }
        let h = act.headers.get(&(ri, tb)).expect("checked above");
        for (ctx, idx, _) in &h.mem {
            if !st.heap.mem.iter().any(|m| m.ctx == cb(*ctx) && m.idx == *idx) {
                self.widen.flush.insert((act.inst, ri, tb as usize));
                fail = true;
            }
        }
        if fail {
            if self.log {
                std::eprintln!("j8jit: restart: virtual/mem mismatch");
            }
            self.restart = true;
            return;
        }
        let kept = hst.heap.mem.iter().filter(|m| Self::is_virtual(&hst, m.val)).filter_map(|m| map.iter().find(|(x, _)| *x == m.val).map(|(_, y)| *y)).collect();
        let regs = slots.iter().filter_map(|(k, _)| if let Key::Reg(i) = k { Some(*i) } else { None }).collect();
        let carried = Carried { regs, mem: h.mem.iter().map(|(c, i, _)| (cb(*c), *i)).collect(), objs: h.objs.iter().map(|(id, _)| *id).collect(), kept };
        if !self.materialize_carried(&mut st, &carried, &map, b) {
            for &k in keys.iter().filter(|k| Self::is_virtual(&hst, get(&hst, **k))) {
                self.widen.real.insert(key(k));
            }
            for (mi, _) in hst.heap.mem.iter().enumerate().filter(|(_, m)| Self::is_virtual(&hst, m.val)) {
                self.widen.real.insert(key(Key::Mem(mi)));
            }
            if self.log {
                std::eprintln!("j8jit: restart: a virtual object inside one the loop carries");
            }
            self.restart = true;
            return;
        }
        let mut inputs: Vec<(V, V)> = Vec::new();
        for (k, phi) in &slots {
            let mut v = get(&st, *k);
            if self.g.rep(*phi) == Rep::Word && v != *phi {
                let own = match self.g.op(v) {
                    Op::Untag(w) | Op::CheckObject(w, _) => *w == *phi,
                    _ => st.heap.known.contains(&Fact::Object(*phi, v)),
                };
                if own {
                    v = *phi;
                }
            }
            inputs.push((*phi, v));
        }
        let poll_fs = self.g.blocks[b as usize].insts.iter().rev().find_map(|&i| match self.g.op(i) {
            Op::Poll(fs) => Some(*fs),
            _ => None,
        });
        let h = act.headers.get(&(ri, tb)).expect("checked above");
        let hobjs = h.objs.clone();
        for (hid, phis) in &hobjs {
            let Some((_, bid)) = map.iter().find(|(x, _)| x == hid) else { continue };
            let Some(bo) = Self::vobj(&st, *bid).cloned() else { continue };
            for (j, phi) in phis.iter().enumerate() {
                let mut v = if j == 0 { bo.proto } else { bo.fields[j - 1] };
                if j == 0
                    && v != *phi
                    && let Some(fs) = poll_fs
                {
                    let eq = self.emit_before_end(b, Op::CmpWord(Cond::Eq, v, *phi), Rep::Bool);
                    self.emit_before_end(b, Op::Check(eq, true, fs), Rep::None);
                    v = *phi;
                }
                inputs.push((*phi, v));
            }
        }
        for (ctx, idx, phi) in &h.mem {
            if let Some(m) = st.heap.mem.iter().find(|m| m.ctx == cb(*ctx) && m.idx == *idx) {
                inputs.push((*phi, m.val));
            }
        }
        let hm = h.mem.clone();
        let tracked = h.st.heap.mem.clone();
        for m in st.heap.mem.clone() {
            if m.dirty && !tracked.iter().any(|x| cb(x.ctx) == m.ctx && x.idx == m.idx) {
                self.write_back(&mut st, &m, Some(b));
            }
        }
        for (phi, v) in &inputs {
            let want = self.g.rep(*phi);
            let have = self.g.rep(*v);
            if self.is_wasm() {
                let Some(at) = slots.iter().find(|(_, p)| p == phi).map(|(k, _)| key(*k)) else { continue };
                if let Some(rep) = self.wasm_widen(*phi, *v, self.widen.word.get(&at).copied()) {
                    self.widen.word.insert(at, rep);
                    self.again = true;
                }
                continue;
            }
            if Self::join(want, have) != want {
                if self.log {
                    std::eprintln!("j8jit: phi {phi} wants {want:?} has {have:?}");
                }
                let k = slots.iter().find(|(_, p)| p == phi).map(|(k, _)| *k).or_else(|| hm.iter().position(|(_, _, p)| p == phi).map(Key::Mem));
                if let Some(k) = k {
                    self.widen.word.insert(key(k), Self::join(want, have));
                    if self.log {
                        std::eprintln!("j8jit: restart: rep widen");
                    }
                    self.restart = true;
                    return;
                }
                for (k, hv) in keys.iter().map(|k| (*k, get(&hst, *k))) {
                    if Self::is_virtual(&hst, hv) {
                        self.widen.real.insert(key(k));
                    }
                }
                if self.log {
                    std::eprintln!("j8jit: restart: field rep");
                }
                self.restart = true;
                return;
            }
        }
        self.retarget(b, hb);
        self.g.blocks[hb as usize].preds.push(b);
        for (phi, v) in inputs {
            let want = self.g.rep(phi);
            let v = self.convert_at(b, v, want);
            if let Op::Phi(ins) = &mut self.g.insts[phi as usize].op {
                ins.push(v);
            }
        }
    }

    fn same_shape(a: Option<ShapeKey>, b: Option<ShapeKey>) -> bool {
        a == b
    }

    fn reg(st: &St, r: u16) -> R<V> {
        st.r.get(st.base + usize::from(r)).copied().ok_or(Reject::Unsupported)
    }

    fn set_reg(st: &mut St, r: u16, v: V) -> R<()> {
        *st.r.get_mut(st.base + usize::from(r)).ok_or(Reject::Unsupported)? = v;
        Ok(())
    }

    /// The running function's `[new.target, this]` when it constructs.
    fn construct_of(act: &Act<'e>, st: &St) -> Option<(V, V)> {
        act.construct.then(|| (st.r[st.base - 2], st.r[st.base - 1]))
    }

    fn as_int(&mut self, act: &Act<'e>, st: &mut St, v: V, pc: usize) -> R<Option<V>> {
        if self.hint(act.id, pc) & HINT_FLOAT != 0 {
            return Ok(None);
        }
        match self.g.rep(v) {
            Rep::I32 => Ok(Some(v)),
            Rep::F64 => {
                let fs = self.state(act, st, pc);
                let i = self.emit(Op::FloatToInt(v, fs), Rep::I32);
                Self::replace(st, v, i);
                Ok(Some(i))
            }
            Rep::Word => {
                if Self::is_virtual(st, v) {
                    return Err(Reject::Unsupported);
                }
                if let Some(w) = self.const_word(v) {
                    let x = f64::from_bits(w);
                    #[expect(clippy::cast_possible_truncation, reason = "checked by converting back")]
                    let i = x as i32;
                    if w < ValueBits::BOXED_MIN && f64::from(i) == x && !(i == 0 && x.is_sign_negative()) {
                        return Ok(Some(self.int(i)));
                    }
                    return Ok(None);
                }
                let fs = self.state(act, st, pc);
                let i = self.emit(Op::UnboxInt(v, fs), Rep::I32);
                Self::replace(st, v, i);
                Ok(Some(i))
            }
            _ => Ok(None),
        }
    }

    fn as_float(&mut self, act: &Act<'e>, st: &mut St, v: V, pc: usize) -> R<Option<V>> {
        if self.hint(act.id, pc) & HINT_GENERIC != 0 {
            return Ok(None);
        }
        match self.g.rep(v) {
            Rep::F64 => Ok(Some(v)),
            Rep::I32 => Ok(Some(self.emit(Op::IntToFloat(v), Rep::F64))),
            Rep::Word => {
                if Self::is_virtual(st, v) {
                    return Ok(None);
                }
                if let Some(w) = self.const_word(v) {
                    if w < ValueBits::BOXED_MIN {
                        return Ok(Some(self.emit(Op::F64(f64::from_bits(w)), Rep::F64)));
                    }
                    return Ok(None);
                }
                let fs = self.state(act, st, pc);
                let f = self.emit(Op::UnboxFloat(v, fs), Rep::F64);
                Self::replace(st, v, f);
                Ok(Some(f))
            }
            _ => Ok(None),
        }
    }

    fn numbers(&mut self, act: &Act<'e>, st: &mut St, l: V, r: V, pc: usize) -> R<Option<(V, V, bool)>> {
        let float_hint = self.hint(act.id, pc) & HINT_FLOAT != 0;
        let lr = self.g.rep(l);
        let rr = self.g.rep(r);
        if !float_hint && lr != Rep::F64 && rr != Rep::F64 {
            let a = self.as_int(act, st, l, pc)?;
            if let Some(a) = a {
                let b = self.as_int(act, st, r, pc)?;
                if let Some(b) = b {
                    return Ok(Some((a, b, true)));
                }
                let fa = self.as_float(act, st, a, pc)?;
                let fb = self.as_float(act, st, r, pc)?;
                return Ok(fa.zip(fb).map(|(x, y)| (x, y, false)));
            }
        }
        let fa = self.as_float(act, st, l, pc)?;
        let fb = self.as_float(act, st, r, pc)?;
        Ok(fa.zip(fb).map(|(x, y)| (x, y, false)))
    }

    fn arith(&mut self, act: &Act<'e>, st: &mut St, op: BinaryOp, l: V, r: V, pc: usize) -> R<V> {
        let int_op = match op {
            BinaryOp::Add => Some(IntOp::Add),
            BinaryOp::Sub => Some(IntOp::Sub),
            BinaryOp::Mul => Some(IntOp::Mul),
            BinaryOp::Rem => Some(IntOp::Mod),
            BinaryOp::BitAnd => Some(IntOp::And),
            BinaryOp::BitOr => Some(IntOp::Or),
            BinaryOp::BitXor => Some(IntOp::Xor),
            BinaryOp::Shl => Some(IntOp::Shl),
            BinaryOp::Shr => Some(IntOp::Sar),
            BinaryOp::UShr => Some(IntOp::Shr),
            _ => None,
        };
        let bitwise = matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr | BinaryOp::UShr);
        if self.hint(act.id, pc) & HINT_GENERIC == 0 {
            if bitwise {
                if let (Some(a), Some(b)) = (self.as_int(act, st, l, pc)?, self.as_int(act, st, r, pc)?) {
                    let fs = (int_op == Some(IntOp::Shr)).then(|| self.state(act, st, pc));
                    return Ok(self.emit(Op::Int(int_op.unwrap_or(IntOp::And), a, b, fs), Rep::I32));
                }
            } else if let Some((a, b, ints)) = self.numbers(act, st, l, r, pc)? {
                if ints && let Some(iop) = int_op {
                    if let (Some(x), Some(y)) = (self.const_int(a), self.const_int(b))
                        && let Some(z) = Self::fold(iop, x, y)
                    {
                        return Ok(self.int(z));
                    }
                    let fs = self.state(act, st, pc);
                    return Ok(self.emit(Op::Int(iop, a, b, Some(fs)), Rep::I32));
                }
                let (fa, fb) = if ints { (self.emit(Op::IntToFloat(a), Rep::F64), self.emit(Op::IntToFloat(b), Rep::F64)) } else { (a, b) };
                return Ok(match op {
                    BinaryOp::Add => self.emit(Op::Float(FloatOp::Add, fa, fb), Rep::F64),
                    BinaryOp::Sub => self.emit(Op::Float(FloatOp::Sub, fa, fb), Rep::F64),
                    BinaryOp::Mul => self.emit(Op::Float(FloatOp::Mul, fa, fb), Rep::F64),
                    BinaryOp::Div => self.emit(Op::Float(FloatOp::Div, fa, fb), Rep::F64),
                    BinaryOp::Rem => self.emit(Op::Call(Helper::ModF, vec![fa, fb], None), Rep::F64),
                    _ => return self.generic_binary(act, st, op, l, r, pc),
                });
            }
        }
        self.generic_binary(act, st, op, l, r, pc)
    }

    fn fold(op: IntOp, x: i32, y: i32) -> Option<i32> {
        match op {
            IntOp::Add => x.checked_add(y),
            IntOp::Sub => x.checked_sub(y),
            IntOp::Mul => x.checked_mul(y).filter(|z| *z != 0 || (x >= 0 && y >= 0)),
            IntOp::And => Some(x & y),
            IntOp::Or => Some(x | y),
            IntOp::Xor => Some(x ^ y),
            _ => None,
        }
    }

    fn helper_call(&mut self, act: &Act<'e>, st: &mut St, h: Helper, args: &[V], pc: usize) -> V {
        let ws: Vec<V> = args.iter().map(|a| self.real(st, *a)).collect();
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(h, ws, Some(fs)), h.rep());
        Self::forget(st);
        v
    }

    fn concat_values(&mut self, act: &Act<'e>, st: &mut St, l: V, r: V, pc: usize) -> V {
        let a = self.real(st, l);
        let b = self.real(st, r);
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::Concat, vec![a, b], Some(fs)), Rep::Word);
        Self::forget(st);
        v
    }

    fn string_empty(&mut self) -> V {
        let raw = self.emit(Op::CtxField(Ctx::EMPTY), Rep::Ptr);
        self.emit(Op::BoxPtr(raw, STRING_TAG), Rep::Word)
    }

    fn string_byte(&mut self, byte: u8) -> V {
        let base = self.emit(Op::CtxField(Ctx::CHARS), Rep::Ptr);
        let raw = self.emit(Op::LoadRaw(base, i32::from(byte) * 8), Rep::Ptr);
        self.emit(Op::BoxPtr(raw, STRING_TAG), Rep::Word)
    }

    fn generic_binary(&mut self, act: &Act<'e>, st: &mut St, op: BinaryOp, l: V, r: V, pc: usize) -> R<V> {
        let a = self.real(st, l);
        let b = self.real(st, r);
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::Binary(op), vec![a, b], Some(fs)), Rep::Word);
        Self::forget(st);
        Ok(v)
    }

    fn compare(&mut self, act: &Act<'e>, st: &mut St, op: CompareOp, l: V, r: V, pc: usize) -> R<V> {
        let cond = match op {
            CompareOp::Lt => Cond::Lt,
            CompareOp::Le => Cond::Le,
            CompareOp::Gt => Cond::Gt,
            CompareOp::Ge => Cond::Ge,
            _ => return Err(Reject::Unsupported),
        };
        if self.hint(act.id, pc) & HINT_GENERIC == 0
            && let Some((a, b, ints)) = self.numbers(act, st, l, r, pc)?
        {
            return Ok(if ints { self.emit(Op::CmpInt(cond, a, b), Rep::Bool) } else { self.emit(Op::CmpFloat(cond, a, b), Rep::Bool) });
        }
        let a = self.real(st, l);
        let b = self.real(st, r);
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::Compare(op), vec![a, b], Some(fs)), Rep::Bool);
        Self::forget(st);
        Ok(v)
    }

    fn plain_word(&self, v: V) -> bool {
        match self.g.op(v) {
            Op::Word(w) => *w >= ValueBits::BOXED_MIN && (*w >> 48) != (0xFFF0 | (u64::from(j8framework::ValueTag::STRING) + 1)),
            _ => matches!(self.g.rep(v), Rep::Ptr | Rep::Ctx | Rep::Bool),
        }
    }

    fn strict_equals(&mut self, act: &Act<'e>, st: &mut St, l: V, r: V, pc: usize) -> R<V> {
        let (lr, rr) = (self.g.rep(l), self.g.rep(r));
        if (matches!(lr, Rep::I32 | Rep::F64) || matches!(rr, Rep::I32 | Rep::F64))
            && let Some((a, b, ints)) = self.numbers(act, st, l, r, pc)?
        {
            return Ok(if ints { self.emit(Op::CmpInt(Cond::Eq, a, b), Rep::Bool) } else { self.emit(Op::CmpFloat(Cond::Eq, a, b), Rep::Bool) });
        }
        if Self::is_virtual(st, l) || Self::is_virtual(st, r) {
            return Ok(self.emit(Op::I32(i32::from(l == r)), Rep::Bool));
        }
        if self.plain_word(l) || self.plain_word(r) {
            let a = self.word_of(l);
            let b = self.word_of(r);
            return Ok(self.emit(Op::CmpWord(Cond::Eq, a, b), Rep::Bool));
        }
        let a = self.word_of(l);
        let b = self.word_of(r);
        Ok(self.emit(Op::Call(Helper::StrictEquals, vec![a, b], None), Rep::Bool))
    }

    fn truthy(&mut self, st: &mut St, v: V) -> V {
        match self.g.rep(v) {
            Rep::Bool => v,
            Rep::I32 => {
                let z = self.int(0);
                self.emit(Op::CmpInt(Cond::Ne, v, z), Rep::Bool)
            }
            Rep::F64 => {
                let z = self.emit(Op::F64(0.0), Rep::F64);
                self.emit(Op::CmpFloat(Cond::Ne, v, z), Rep::Bool)
            }
            Rep::Ptr | Rep::Ctx => self.emit(Op::I32(1), Rep::Bool),
            _ => {
                if Self::is_virtual(st, v) {
                    return self.emit(Op::I32(1), Rep::Bool);
                }
                match self.const_word(v) {
                    Some(ValueBits::TRUE) => self.emit(Op::I32(1), Rep::Bool),
                    Some(ValueBits::FALSE | ValueBits::UNDEFINED | ValueBits::NULL) => self.emit(Op::I32(0), Rep::Bool),
                    _ => self.emit(Op::Call(Helper::ToBoolean, vec![v], None), Rep::Bool),
                }
            }
        }
    }

    fn closure_env_on(&mut self, st: &mut St, f: V) -> V {
        let made = st.heap.known.iter().find_map(|x| match x {
            Fact::Env(p, c) if *p == f => Some(*c),
            _ => None,
        });
        if let Some(c) = made {
            return c;
        }
        let fast = self.load(st, LOAD_PTR, f, Self::off(Layout::OBJECT_CALL));
        self.load(st, LOAD_RAW, fast, Self::off(Layout::FAST_CLOSURE + Layout::CLOSURE_ENV))
    }

    fn off(x: usize) -> i32 {
        i32::try_from(x).unwrap_or(i32::MAX)
    }

    fn ctx_ptr(&mut self, v: V) -> V {
        match self.g.rep(v) {
            Rep::Ctx => v,
            _ => self.emit(Op::Untag(v), Rep::Ctx),
        }
    }

    fn distinct(&mut self, act: &Act<'e>, st: &mut St, a: V, b: V, pc: usize) {
        if st.heap.known.contains(&Fact::Distinct(a, b)) || st.heap.known.contains(&Fact::Distinct(b, a)) {
            return;
        }
        let fs = self.state(act, st, pc);
        let eq = self.emit(Op::CmpWord(Cond::Eq, a, b), Rep::Bool);
        self.emit(Op::Check(eq, false, fs), Rep::None);
        st.heap.known.push(Fact::Distinct(a, b));
    }

    fn load_slot(&mut self, act: &Act<'e>, st: &mut St, ctx: V, idx: u32, pc: usize) -> V {
        if let Some(m) = st.heap.mem.iter().find(|m| m.ctx == ctx && m.idx == idx) {
            return m.val;
        }
        let alias = self.hint(act.id, pc) & HINT_GENERIC != 0;
        for m in st.heap.mem.clone() {
            if m.idx == idx && m.ctx != ctx {
                if alias {
                    if m.dirty {
                        self.write_back(st, &m, None);
                    }
                } else {
                    self.distinct(act, st, m.ctx, ctx, pc);
                }
            }
        }
        let cell = self.emit(Op::ContextCell(ctx, idx), Rep::Ptr);
        let v = self.emit(Op::LoadWord(cell, 0), Rep::Word);
        st.heap.mem.push(Mem { ctx, idx, val: v, dirty: false });
        v
    }

    fn store_slot(&mut self, act: &Act<'e>, st: &mut St, ctx: V, idx: u32, v: V, pc: usize) {
        let alias = self.hint(act.id, pc) & HINT_GENERIC != 0;
        let others: Vec<Mem> = st.heap.mem.iter().filter(|m| m.idx == idx && m.ctx != ctx).cloned().collect();
        for m in others {
            if alias {
                if m.dirty {
                    self.write_back(st, &m, None);
                }
                st.heap.mem.retain(|x| !(x.idx == idx && x.ctx == m.ctx));
            } else {
                self.distinct(act, st, m.ctx, ctx, pc);
            }
        }
        match st.heap.mem.iter_mut().find(|m| m.ctx == ctx && m.idx == idx) {
            Some(m) => {
                m.val = v;
                m.dirty = true;
            }
            None => st.heap.mem.push(Mem { ctx, idx, val: v, dirty: true }),
        }
    }

    fn context_up(&mut self, ctx: V, depth: u16) -> V {
        let mut c = ctx;
        for _ in 0..depth {
            c = self.emit(Op::LoadRaw(c, Self::off(Layout::ENV_PARENT)), Rep::Ctx);
        }
        c
    }

    fn prop_cell(&mut self, o: V, slot: usize) -> V {
        if slot < Layout::INLINE_PROPS { o } else { self.emit(Op::StoreCellAddr(o, u32::try_from(slot).unwrap_or(0)), Rep::Ptr) }
    }

    fn prop_off(slot: usize) -> i32 {
        if slot < Layout::INLINE_PROPS { Self::off(Layout::OBJECT_INLINE + slot * Layout::CELL) } else { 0 }
    }

    fn keep(&mut self, s: Option<ShapeKey>) {
        self.keep.extend(s);
    }

    fn object(&mut self, act: &Act<'e>, st: &mut St, v: V, pc: usize) -> V {
        match self.g.rep(v) {
            Rep::Ptr => v,
            _ => {
                if let Some(Fact::Object(_, p)) = st.heap.known.iter().find(|f| matches!(f, Fact::Object(w, _) if *w == v)) {
                    let p = *p;
                    Self::replace(st, v, p);
                    return p;
                }
                let fs = self.state(act, st, pc);
                let p = self.emit(Op::CheckObject(v, fs), Rep::Ptr);
                Self::replace(st, v, p);
                st.heap.known.push(Fact::Object(v, p));
                if let Some(c) = st.heap.known.iter().find_map(|f| match f {
                    Fact::Env(w, c) if *w == v => Some(*c),
                    _ => None,
                }) {
                    st.heap.known.push(Fact::Env(p, c));
                }
                p
            }
        }
    }

    fn get_named(&mut self, act: &Act<'e>, st: &mut St, obj: V, name: usize, pc: usize) -> R<V> {
        let fb = act.js().property(pc);
        let key = act.js().name(name);
        if Self::vobj(st, obj).is_none()
            && self.hint(act.id, pc) & HINT_GENERIC == 0
            && let Some(kind) = act.js().string_property(pc)
        {
            match kind {
                j8executor::StringFeedback::Length => return Ok(self.string_length(act, st, obj, pc)),
                j8executor::StringFeedback::Proto(fb) if fb.to.is_none() && (fb.shape.is_some() || fb.depth >= 1) => return Ok(self.string_proto_load(act, st, obj, &fb, key, pc)),
                j8executor::StringFeedback::Proto(_) => {
                    let w = self.real(st, obj);
                    return self.generic_get(act, st, w, name, pc);
                }
            }
        }
        if let Some(o) = Self::vobj(st, obj).cloned() {
            if let Some(i) = o.shape.and_then(|s| unsafe { s.shape() }.find(key)) {
                return Ok(o.fields[i]);
            }
            if let Some(fb) = &fb
                && fb.depth >= 1
                && Self::same_shape(o.shape, fb.shape)
                && self.hint(act.id, pc) & HINT_GENERIC == 0
            {
                return Ok(self.proto_load(act, st, o.proto, fb, key, pc));
            }
            let w = self.real(st, obj);
            return self.generic_get(act, st, w, name, pc);
        }
        match fb {
            Some(fb) if self.hint(act.id, pc) & HINT_GENERIC == 0 && fb.to.is_none() && (fb.shape.is_some() || fb.depth >= 1) => {
                let p = self.object(act, st, obj, pc);
                self.shape_check(act, st, p, fb.shape, pc);
                if fb.depth == 0 {
                    let c = self.prop_cell(p, fb.slot);
                    let v = self.load(st, LOAD_WORD, c, Self::prop_off(fb.slot));
                    return Ok(self.guard_lazy(act, st, v, key, pc));
                }
                let proto = self.load(st, LOAD_PTR, p, Self::off(Layout::OBJECT_PROTO));
                if fb.shape.is_none() {
                    let fs = self.state(act, st, pc);
                    let z = self.emit(Op::Word(0), Rep::Word);
                    let gone = self.emit(Op::CmpWord(Cond::Eq, proto, z), Rep::Bool);
                    self.emit(Op::Check(gone, false, fs), Rep::None);
                }
                Ok(self.proto_load(act, st, proto, &fb, key, pc))
            }
            _ => {
                let w = self.real(st, obj);
                self.generic_get(act, st, w, name, pc)
            }
        }
    }

    fn string_length(&mut self, act: &Act<'e>, st: &mut St, obj: V, pc: usize) -> V {
        let w = self.real(st, obj);
        let fs = self.state(act, st, pc);
        let p = self.emit(Op::CheckString(w, fs), Rep::Ptr);
        let n = self.emit(Op::Load32(p, Self::off(Layout::STR_UNITS)), Rep::I32);
        let z = self.int(0);
        let neg = self.emit(Op::CmpInt(Cond::Lt, n, z), Rep::Bool);
        self.emit(Op::Check(neg, false, fs), Rep::None);
        n
    }

    fn string_proto_load(&mut self, act: &Act<'e>, st: &mut St, obj: V, fb: &j8executor::PropertyFeedback, name: &str, pc: usize) -> V {
        let w = self.real(st, obj);
        let fs = self.state(act, st, pc);
        self.emit(Op::CheckString(w, fs), Rep::Ptr);
        let proto = self.emit(Op::CtxField(Ctx::STRING_PROTO), Rep::Ptr);
        self.shape_check(act, st, proto, fb.shape, pc);
        if fb.depth == 0 {
            let c = self.prop_cell(proto, fb.slot);
            let v = self.load(st, LOAD_WORD, c, Self::prop_off(fb.slot));
            return self.guard_lazy(act, st, v, name, pc);
        }
        let next = self.load(st, LOAD_PTR, proto, Self::off(Layout::OBJECT_PROTO));
        let fs = self.state(act, st, pc);
        let z = self.emit(Op::Word(0), Rep::Word);
        let gone = self.emit(Op::CmpWord(Cond::Eq, next, z), Rep::Bool);
        self.emit(Op::Check(gone, false, fs), Rep::None);
        self.proto_load(act, st, next, fb, name, pc)
    }

    fn proto_load(&mut self, act: &Act<'e>, st: &mut St, proto: V, fb: &j8executor::PropertyFeedback, name: &str, pc: usize) -> V {
        let mut p = proto;
        for (i, s) in fb.chain.iter().enumerate() {
            self.shape_check(act, st, p, Some(*s), pc);
            if i + 1 < fb.chain.len() {
                p = self.load(st, LOAD_PTR, p, Self::off(Layout::OBJECT_PROTO));
            }
        }
        let c = self.prop_cell(p, fb.slot);
        let v = self.load(st, LOAD_WORD, c, Self::prop_off(fb.slot));
        self.guard_lazy(act, st, v, name, pc)
    }

    fn guard_lazy(&mut self, act: &Act<'e>, st: &mut St, v: V, name: &str, pc: usize) -> V {
        if Lazy::possible(name) {
            let fs = self.state(act, st, pc);
            self.emit(Op::CheckNotLazy(v, fs), Rep::None);
        }
        v
    }

    fn generic_get(&mut self, act: &Act<'e>, st: &mut St, w: V, name: usize, pc: usize) -> R<V> {
        if self.log {
            std::eprintln!("j8jit: generic get {} at {:?}@{pc}", act.js().name(name), act.id);
        }
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::GetNamed(act.id, u32::try_from(name).unwrap_or(0)), vec![w], Some(fs)), Rep::Word);
        Self::forget(st);
        Ok(v)
    }

    #[expect(clippy::too_many_arguments, reason = "a store's parts")]
    fn set_named(&mut self, act: &Act<'e>, st: &mut St, obj: V, name: usize, v: V, store: Store, pc: usize) -> R<()> {
        let assign = store != Store::Define;
        let fb = act.js().property(pc);
        if let Some(o) = Self::vobj(st, obj).cloned()
            && let Some(fb) = &fb
            && self.hint(act.id, pc) & HINT_GENERIC == 0
            && Self::same_shape(o.shape, fb.shape)
        {
            match &fb.to {
                Some(to) if fb.slot == o.fields.len() => {
                    if assign {
                        let mut p = o.proto;
                        for (i, s) in fb.chain.iter().enumerate() {
                            self.shape_check(act, st, p, Some(*s), pc);
                            p = self.load(st, LOAD_PTR, p, Self::off(Layout::OBJECT_PROTO));
                            if i + 1 == fb.chain.len() && !st.heap.known.contains(&Fact::NoProto(p)) {
                                let fs = self.state(act, st, pc);
                                let z = self.emit(Op::Word(0), Rep::Word);
                                let none = self.emit(Op::CmpWord(Cond::Eq, p, z), Rep::Bool);
                                self.emit(Op::Check(none, true, fs), Rep::None);
                                st.heap.known.push(Fact::NoProto(p));
                            }
                        }
                        if fb.chain.is_empty() {
                            return self.generic_set(act, st, obj, name, v, store, pc);
                        }
                    }
                    self.keep(Some(*to));
                    if let Some((_, x)) = st.heap.objs.iter_mut().find(|(id, _)| *id == obj) {
                        x.shape = Some(*to);
                        x.fields.push(v);
                    }
                    return Ok(());
                }
                None if fb.slot < o.fields.len() => {
                    if let Some((_, x)) = st.heap.objs.iter_mut().find(|(id, _)| *id == obj) {
                        x.fields[fb.slot] = v;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        if !Self::is_virtual(st, obj)
            && let Some(fb) = &fb
            && fb.to.is_none()
            && fb.shape.is_some()
            && self.hint(act.id, pc) & HINT_GENERIC == 0
        {
            let p = self.object(act, st, obj, pc);
            self.shape_check(act, st, p, fb.shape, pc);
            let w = self.real(st, v);
            let c = self.prop_cell(p, fb.slot);
            self.emit(Op::StoreCell(c, Self::prop_off(fb.slot), w), Rep::None);
            Self::stored(st);
            if fb.shape == self.js().realm.global {
                self.global_stored(st);
            }
            return Ok(());
        }
        self.generic_set(act, st, obj, name, v, store, pc)
    }

    #[expect(clippy::too_many_arguments, reason = "a store's parts")]
    fn generic_set(&mut self, act: &Act<'e>, st: &mut St, obj: V, name: usize, v: V, store: Store, pc: usize) -> R<()> {
        if self.log {
            std::eprintln!("j8jit: generic set {} at {:?}@{pc} (virtual {})", act.js().name(name), act.id, Self::is_virtual(st, obj));
            if let Some(fb) = act.js().property(pc) {
                let vo = Self::vobj(st, obj);
                std::eprintln!(
                    "   fb shape {:?} slot {} depth {} chain {} to {:?}; virtual shape {:?} fields {:?}",
                    fb.shape.map(ShapeKey::id),
                    fb.slot,
                    fb.depth,
                    fb.chain.len(),
                    fb.to.map(ShapeKey::id),
                    vo.map(|o| o.shape.map(ShapeKey::id)),
                    vo.map(|o| o.fields.len())
                );
            }
        }
        let o = self.real(st, obj);
        let w = self.real(st, v);
        self.flush(st);
        let fs = self.state(act, st, pc);
        self.emit(Op::Call(Helper::SetNamed(act.id, u32::try_from(name).unwrap_or(0), store), vec![o, w], Some(fs)), Rep::None);
        Self::forget(st);
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "a call's parts")]
    fn call(&mut self, act: &mut Act<'e>, st: &mut St, callee: V, this: V, args: Vec<V>, pc: usize, dest: u16) -> R<V> {
        if self.hint(act.id, pc) & HINT_GENERIC == 0
            && let Some(d) = self.known_direct(act, pc, args.len())
        {
            return Ok(self.direct_call(act, st, callee, this, args, d, pc));
        }
        let target = self.known_target(act, pc);
        if let Some(t) = target
            && self.hint(act.id, pc) & HINT_GENERIC == 0
        {
            let tf = self.js().exe.jit_function(t);
            self.codes.push(t);
            if tf.plain()
                && !tf.class_constructor()
                && let Some(this) = self.receiver(st, tf, this)
            {
                let p = self.checked_callee(act, st, callee, t, pc);
                if self.inlinable(act, tf, pc) {
                    return self.inline(act, st, p, tf, this, args, None, pc, dest);
                }
                if args.len() <= 3 {
                    let cw = if self.g.rep(callee) == Rep::Word { callee } else { self.word_of(p) };
                    let tw = self.real(st, this);
                    let aw: Vec<V> = args.iter().map(|a| self.real(st, *a)).collect();
                    self.flush(st);
                    let fs = self.state(act, st, pc);
                    let k = self.target(t);
                    let v = self.emit(Op::CallJit(k, cw, tw, aw, fs), Rep::Word);
                    Self::forget(st);
                    if self.hint(act.id, pc + 1) & HINT_FLOAT == 0 {
                        let mut after = st.clone();
                        Self::set_reg(&mut after, dest, v)?;
                        let fs = self.state(act, &after, pc + 1);
                        return Ok(self.emit(Op::UnboxInt(v, fs), Rep::I32));
                    }
                    return Ok(v);
                }
            }
        }
        if args.len() + 2 > ARGS_WORDS {
            return Err(Reject::Unsupported);
        }
        let cw = self.real(st, callee);
        let tw = self.real(st, this);
        let mut ins = vec![cw, tw];
        for a in args {
            ins.push(self.real(st, a));
        }
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::Call, ins, Some(fs)), Rep::Word);
        Self::forget(st);
        Ok(v)
    }

    fn known_direct(&self, act: &Act<'e>, pc: usize, arity: usize) -> Option<Direct> {
        let CallSeen::Native(native) = act.js().call(pc) else { return None };
        let native = u64::try_from(native).ok()?;
        let arity = u8::try_from(arity).ok()?;
        self.js().realm.directs.iter().copied().find(|d| d.native == native && d.arity == arity)
    }

    #[expect(clippy::too_many_arguments, reason = "a call's parts")]
    fn direct_call(&mut self, act: &mut Act<'e>, st: &mut St, callee: V, this: V, args: Vec<V>, d: Direct, pc: usize) -> V {
        let cw = self.real(st, callee);
        self.guard_native(act, st, callee, d.native, pc);
        let tw = self.real(st, this);
        let mut ins = vec![cw, tw];
        for a in args {
            ins.push(self.real(st, a));
        }
        self.flush(st);
        let fs = self.state(act, st, pc);
        let h = if d.inline_push && d.arity == 1 { Helper::InlinePush(d.index) } else { Helper::Direct(d.index, d.out) };
        let v = self.emit(Op::Call(h, ins, Some(fs)), h.rep());
        Self::forget(st);
        v
    }

    fn guard_native(&mut self, act: &Act<'e>, st: &mut St, callee: V, native: u64, pc: usize) {
        let p = self.object(act, st, callee, pc);
        let fs = self.state(act, st, pc);
        self.emit(Op::CheckNative(p, native, fs), Rep::None);
    }

    fn checked_callee(&mut self, act: &Act<'e>, st: &mut St, callee: V, t: FuncId, pc: usize) -> V {
        if let Op::Global(k, None, fs) = self.g.op(callee).clone() {
            self.g.insts[callee as usize].op = Op::Global(k, Some(t), fs);
            let p = self.emit(Op::Untag(callee), Rep::Ptr);
            Self::replace(st, callee, p);
            return p;
        }
        if let Op::Global(_, Some(x), _) = self.g.op(callee)
            && *x == t
        {
            return self.emit(Op::Untag(callee), Rep::Ptr);
        }
        let p = self.object(act, st, callee, pc);
        if !st.heap.known.contains(&Fact::Func(p, t)) {
            let fs = self.state(act, st, pc);
            self.emit(Op::CheckFunc(p, t, fs), Rep::None);
            st.heap.known.push(Fact::Func(p, t));
        }
        p
    }

    fn target(&mut self, t: FuncId) -> u32 {
        match self.targets.iter().position(|x| *x == t) {
            Some(i) => u32::try_from(i).unwrap_or(0),
            None => {
                self.targets.push(t);
                u32::try_from(self.targets.len() - 1).unwrap_or(0)
            }
        }
    }

    fn receiver(&mut self, st: &St, tf: Function<'_>, this: V) -> Option<V> {
        if !tf.wraps_this() || matches!(self.g.rep(this), Rep::Ptr) || Self::is_virtual(st, this) {
            return Some(this);
        }
        match self.const_word(this) {
            Some(ValueBits::UNDEFINED | ValueBits::NULL) => {
                let g = self.emit(Op::CtxField(Ctx::GLOBAL), Rep::Ptr);
                Some(g)
            }
            _ => None,
        }
    }

    fn known_target(&self, act: &Act<'e>, pc: usize) -> Option<FuncId> {
        let CallSeen::Function(t) = act.js().call(pc) else { return None };
        self.js().exe.jit_live_function(t).is_some().then_some(t)
    }

    fn inlinable(&self, act: &Act<'e>, tf: Function<'_>, pc: usize) -> bool {
        if act.depth + 1 >= INLINE_DEPTH || tf.len() > INLINE_SIZE || self.hint(act.id, pc) & HINT_NO_INLINE != 0 {
            return false;
        }
        let mut c = act.caller.clone();
        let mut seen = usize::from(tf.id() == act.id);
        while let Some(x) = c {
            seen += usize::from(x.func == tf.id());
            c = x.parent.clone();
        }
        if seen > RECURSIVE_INLINE {
            return false;
        }
        self.cfgs.get(&tf.id().0).map_or_else(|| Cfg::new(Unit::Js(tf)).ok, |c| c.ok)
    }

    /// Inlines a call of `tf` (Discussion #153, 5a): the callee's window is a fresh set of registers, `r0` the
    /// closure, `r1` the receiver, then the arguments; its result goes to the caller's `dest`.
    #[expect(clippy::too_many_arguments, reason = "a call's parts")]
    fn inline(&mut self, act: &mut Act<'e>, st: &mut St, fp: V, tf: Function<'e>, this: V, args: Vec<V>, construct: Option<(V, V)>, pc: usize, dest: u16) -> R<V> {
        let cfg = self.cfg(Unit::Js(tf));
        let dest = st.base + usize::from(dest);
        if dest >= st.r.len() {
            return Err(Reject::Unsupported);
        }
        let caller =
            Rc::new(Caller { func: act.id, pc: u32::try_from(pc + 1).unwrap_or(0), argc: act.argc, base: st.base, len: st.r.len() - st.base, construct: act.construct, parent: act.caller.clone() });
        let outer = st.r.len();
        let mut regs = st.r.clone();
        if let Some((nt, this)) = construct {
            regs.extend([nt, this]);
        }
        let base = regs.len();
        regs.resize(base + cfg.regs, self.undef);
        regs[base] = fp;
        regs[base + 1] = this;
        for (i, a) in args.iter().take(tf.params()).enumerate() {
            regs[base + 2 + i] = *a;
        }
        let inner = St { r: regs, base, heap: core::mem::take(&mut st.heap), owed: st.owed, at: usize::MAX };
        let regions = vec![Region { start: 0, end: tf.len().saturating_sub(1), peel: None }];
        let mut a = self.activation(Unit::Js(tf), u32::try_from(args.len()).unwrap_or(0), construct.is_some(), Some(caller), act.depth + 1, regions);
        let start = self.jump(u32::MAX);
        a.edges.entry((0, 0)).or_default().push((start, inner));
        if self.walk(&mut a).is_err() {
            if self.log {
                std::eprintln!("j8jit: restart: inline restart");
            }
            self.restart = true;
            return Err(Reject::Unsupported);
        }
        let rets = core::mem::take(&mut a.rets);
        if rets.is_empty() {
            self.cur = None;
            return Ok(self.undef);
        }
        let join = self.g.add_block();
        for (b, _, _) in &rets {
            self.retarget(*b, join);
        }
        self.g.blocks[join as usize].preds = rets.iter().map(|(b, _, _)| *b).collect();
        // Back in the caller: its window (which the callee may have changed by materializing) with the result.
        let mut edges: Vec<(B, St)> = rets
            .iter()
            .map(|(b, v, s)| {
                let mut s = s.clone();
                s.r.truncate(outer);
                s.base = st.base;
                s.at = st.at;
                s.r[dest] = *v;
                (*b, s)
            })
            .collect();
        let keep = edges.iter().map(|(_, s)| s.owed).min().unwrap_or(0);
        for (p, s) in &mut edges {
            self.settle(*p, s, keep);
        }
        if edges.len() == 1 {
            let (_, s) = edges.pop().expect("one edge");
            self.cur = Some(join);
            let v = s.r[dest];
            *st = s;
            return Ok(v);
        }
        // Every register the returns disagree on: a virtual object must be real to join, then a phi.
        loop {
            let mut changed = false;
            for i in 0..outer {
                let vals: Vec<V> = edges.iter().map(|(_, s)| s.r[i]).collect();
                if vals.iter().all(|x| *x == vals[0]) {
                    continue;
                }
                for (p, s) in &mut edges {
                    let v = s.r[i];
                    if Self::is_virtual(s, v) {
                        self.materialize(s, v, Some(*p));
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let mut mem = Vec::new();
        for m in &edges[0].1.heap.mem {
            if edges.iter().all(|(_, s)| s.heap.mem.iter().any(|x| x.ctx == m.ctx && x.idx == m.idx && x.val == m.val)) {
                mem.push(m.clone());
            }
        }
        for (p, s) in &mut edges {
            for m in s.heap.mem.clone() {
                if m.dirty && !mem.iter().any(|x: &Mem| x.ctx == m.ctx && x.idx == m.idx) {
                    self.write_back(s, &m, Some(*p));
                }
            }
        }
        let mut objs = Vec::new();
        for (id, o) in &edges[0].1.heap.objs {
            if edges.iter().all(|(_, s)| Self::vobj(s, *id).is_some_and(|x| x.fields == o.fields && x.proto == o.proto && Self::same_shape(x.shape, o.shape))) {
                objs.push((*id, o.clone()));
            }
        }
        for (p, s) in &mut edges {
            let ids: Vec<V> = s.heap.objs.iter().map(|(id, _)| *id).collect();
            for id in ids {
                if !objs.iter().any(|(x, _)| *x == id) && Self::reachable(s, id) {
                    self.materialize(s, id, Some(*p));
                }
            }
        }
        // Registers last: writing back and materializing above may still have changed them.
        let mut merged = Vec::with_capacity(outer);
        for i in 0..outer {
            let vals: Vec<V> = edges.iter().map(|(_, s)| s.r[i]).collect();
            if vals.iter().all(|x| *x == vals[0]) {
                merged.push(vals[0]);
                continue;
            }
            let rep = vals.iter().map(|v| self.g.rep(*v)).reduce(Self::join).unwrap_or(Rep::Word);
            let rep = if rep == Rep::Bool { Rep::Word } else { rep };
            let ins: Vec<V> = edges.iter().zip(&vals).map(|((p, _), v)| self.convert_at(*p, *v, rep)).collect();
            merged.push(self.g.push_phi(join, ins, rep));
        }
        let result = merged[dest];
        st.r = merged;
        st.owed = keep;
        let mut known = edges[0].1.heap.known.clone();
        known.retain(|f| edges.iter().all(|(_, s)| s.heap.known.contains(f)));
        let mut done = edges[0].1.heap.done.clone();
        done.retain(|x| edges.iter().all(|(_, s)| s.heap.done.contains(x)));
        st.heap = Heap { objs, mem, known, done };
        self.cur = Some(join);
        Ok(result)
    }

    #[expect(clippy::too_many_arguments, reason = "a construct's parts")]
    fn construct(&mut self, act: &mut Act<'e>, st: &mut St, callee: V, nt: V, args: Vec<V>, pc: usize, dest: u16) -> R<V> {
        if let Some(t) = self.known_target(act, pc)
            && self.hint(act.id, pc) & (HINT_GENERIC | HINT_NO_INLINE) == 0
            && callee == nt
        {
            let tf = self.js().exe.jit_function(t);
            self.codes.push(t);
            if (tf.constructs() || tf.class_constructor())
                && !tf.derived()
                && tf.registers_only()
                && self.inlinable(act, tf, pc)
                && let Some(pfb) = tf.prototype()
                && pfb.depth == 0
                && pfb.to.is_none()
                && pfb.shape.is_some()
            {
                let p = self.checked_callee(act, st, callee, t, pc);
                self.shape_check(act, st, p, pfb.shape, pc);
                let c = self.prop_cell(p, pfb.slot);
                let pw = self.load(st, LOAD_WORD, c, Self::prop_off(pfb.slot));
                let pw = self.guard_lazy(act, st, pw, "prototype", pc);
                let proto = self.object(act, st, pw, pc);
                let id = self.emit(Op::Word(0), Rep::Ptr);
                st.heap.objs.push((id, VObj { proto, shape: None, fields: Vec::new() }));
                let ntw = self.word_of(p);
                return self.inline(act, st, p, tf, id, args, Some((ntw, id)), pc, dest);
            }
        }
        if args.len() + 2 > ARGS_WORDS {
            return Err(Reject::Unsupported);
        }
        let cw = self.real(st, callee);
        let nw = self.real(st, nt);
        let mut ins = vec![cw, nw];
        for a in args {
            ins.push(self.real(st, a));
        }
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::Construct, ins, Some(fs)), Rep::Word);
        Self::forget(st);
        Ok(v)
    }

    /// The constant `k` as a value: numbers unboxed, short strings from the context's tables.
    fn pool(&mut self, act: &Act<'e>, k: usize) -> R<V> {
        Ok(match act.js().constant(k) {
            Some(Constant::Number(x)) => self.number(*x),
            Some(Constant::String(s)) if s.is_empty() => self.string_empty(),
            Some(Constant::String(s)) if s.len() == 1 && s.as_bytes()[0] < 128 => self.string_byte(s.as_bytes()[0]),
            Some(Constant::Utf16(u)) if u.is_empty() => self.string_empty(),
            Some(Constant::Utf16(u)) if u.len() == 1 && u[0] < 128 => self.string_byte(u8::try_from(u[0]).unwrap_or(0)),
            Some(Constant::String(_) | Constant::Utf16(_) | Constant::BigInt(_)) => self.emit(Op::Call(Helper::Constant(act.id, u32::try_from(k).unwrap_or(0)), Vec::new(), None), Rep::Word),
            _ => return Err(Reject::Unsupported),
        })
    }

    fn number(&mut self, x: f64) -> V {
        #[expect(clippy::cast_possible_truncation, reason = "checked by converting back")]
        let i = x as i32;
        if f64::from(i) == x && !(i == 0 && x.is_sign_negative()) { self.int(i) } else { self.emit(Op::F64(x), Rep::F64) }
    }

    /// The JS binary operation of an arithmetic instruction.
    fn binary_op(op: Bc) -> Option<BinaryOp> {
        Some(match op {
            Bc::Add | Bc::AddImm => BinaryOp::Add,
            Bc::Sub => BinaryOp::Sub,
            Bc::Mul => BinaryOp::Mul,
            Bc::Div => BinaryOp::Div,
            Bc::Mod => BinaryOp::Rem,
            Bc::Exp => BinaryOp::Exp,
            Bc::And | Bc::AndImm => BinaryOp::BitAnd,
            Bc::Or | Bc::OrImm => BinaryOp::BitOr,
            Bc::Xor | Bc::XorImm => BinaryOp::BitXor,
            Bc::Shl | Bc::ShlImm => BinaryOp::Shl,
            Bc::Sar | Bc::SarImm => BinaryOp::Shr,
            Bc::Shr | Bc::ShrImm => BinaryOp::UShr,
            _ => return None,
        })
    }

    /// A comparison: what it compares, and whether its result is negated.
    fn compare_op(op: Bc) -> Option<(CompareOp, bool)> {
        Some(match op {
            Bc::Seq | Bc::JumpIfEq | Bc::JumpIfEqImm => (CompareOp::StrictEq, false),
            Bc::Sne | Bc::JumpIfNe | Bc::JumpIfNeImm => (CompareOp::StrictEq, true),
            Bc::LooseEq => (CompareOp::Eq, false),
            Bc::Slt | Bc::JumpIfLt | Bc::JumpIfLtImm => (CompareOp::Lt, false),
            Bc::JumpIfNotLt | Bc::JumpIfNotLtImm => (CompareOp::Lt, true),
            Bc::Sle | Bc::JumpIfLe | Bc::JumpIfLeImm => (CompareOp::Le, false),
            Bc::JumpIfNotLe | Bc::JumpIfNotLeImm => (CompareOp::Le, true),
            Bc::Sgt | Bc::JumpIfGt | Bc::JumpIfGtImm => (CompareOp::Gt, false),
            Bc::JumpIfNotGt | Bc::JumpIfNotGtImm => (CompareOp::Gt, true),
            Bc::Sge | Bc::JumpIfGe | Bc::JumpIfGeImm => (CompareOp::Ge, false),
            Bc::JumpIfNotGe | Bc::JumpIfNotGeImm => (CompareOp::Ge, true),
            _ => return None,
        })
    }

    fn comparison(&mut self, act: &Act<'e>, st: &mut St, op: CompareOp, negate: bool, l: V, r: V, pc: usize) -> R<V> {
        let v = match op {
            CompareOp::StrictEq => self.strict_equals(act, st, l, r, pc)?,
            CompareOp::Eq => {
                let num = |r: Rep| matches!(r, Rep::I32 | Rep::F64);
                if num(self.g.rep(l)) && num(self.g.rep(r)) { self.strict_equals(act, st, l, r, pc)? } else { self.helper_call(act, st, Helper::LooseEquals, &[l, r], pc) }
            }
            _ => self.compare(act, st, op, l, r, pc)?,
        };
        Ok(if negate { self.not(v) } else { v })
    }

    /// `v === w` for a constant word `w`.
    fn is_word(&mut self, v: V, w: u64) -> V {
        let a = self.word_of(v);
        let k = self.word(w);
        self.emit(Op::CmpWord(Cond::Eq, a, k), Rep::Bool)
    }

    fn nullish(&mut self, v: V) -> V {
        let u = self.is_word(v, ValueBits::UNDEFINED);
        let n = self.is_word(v, ValueBits::NULL);
        let either = self.emit(Op::Int(IntOp::Or, u, n, None), Rep::I32);
        let z = self.int(0);
        self.emit(Op::CmpInt(Cond::Ne, either, z), Rep::Bool)
    }

    /// Translates the instruction `w` at `pc` (Discussion #153, topic 4): three-address, every input and the output
    /// named, so the state is only the registers.
    fn insn(&mut self, act: &mut Act<'e>, st: &mut St, pc: usize, w: Insn) -> R<Flow> {
        let Some(op) = w.op() else { return Err(Reject::Unsupported) };
        let (d, a, b) = (w.d(), w.a(), w.b());
        let target = |off: i64| Cfg::at(pc, off);
        let branch_to = target(i64::from(w.off()));
        match op {
            Bc::Mov => {
                let v = Self::reg(st, a)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::LoadInt => {
                let v = self.int(w.imm32().cast_signed());
                Self::set_reg(st, d, v)?;
            }
            Bc::LoadConst => {
                let v = self.pool(act, w.imm32() as usize)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::LoadUndefined => Self::set_reg(st, d, self.undef)?,
            Bc::LoadNull | Bc::LoadTrue | Bc::LoadFalse | Bc::LoadHole => {
                let bits = match op {
                    Bc::LoadNull => ValueBits::NULL,
                    Bc::LoadTrue => ValueBits::TRUE,
                    Bc::LoadFalse => ValueBits::FALSE,
                    _ => ValueBits::UNINIT,
                };
                let v = self.word(bits);
                Self::set_reg(st, d, v)?;
            }
            Bc::Add | Bc::Sub | Bc::Mul | Bc::Div | Bc::Mod | Bc::Exp | Bc::And | Bc::Or | Bc::Xor | Bc::Shl | Bc::Sar | Bc::Shr => {
                let (l, r) = (Self::reg(st, a)?, Self::reg(st, b)?);
                let bin = Self::binary_op(op).ok_or(Reject::Unsupported)?;
                let generic = self.hint(act.id, pc) & HINT_GENERIC != 0;
                let v = match bin {
                    BinaryOp::Add if generic => self.concat_values(act, st, l, r, pc),
                    BinaryOp::Exp => self.generic_binary(act, st, bin, l, r, pc)?,
                    _ => self.arith(act, st, bin, l, r, pc)?,
                };
                Self::set_reg(st, d, v)?;
            }
            Bc::AddImm | Bc::AndImm | Bc::OrImm | Bc::XorImm | Bc::ShlImm | Bc::SarImm | Bc::ShrImm => {
                let l = Self::reg(st, a)?;
                let r = self.int(i32::from(w.imm16()));
                let bin = Self::binary_op(op).ok_or(Reject::Unsupported)?;
                let v = if op == Bc::AddImm && self.hint(act.id, pc) & HINT_GENERIC != 0 {
                    // `++` / `--` on a non-number: ToNumeric first, so never string concatenation, and BigInt stays
                    // BigInt.
                    let n = i8::try_from(w.imm16()).map_err(|_| Reject::Unsupported)?;
                    self.helper_call(act, st, Helper::Increment(n), &[l], pc)
                } else {
                    self.arith(act, st, bin, l, r, pc)?
                };
                Self::set_reg(st, d, v)?;
            }
            Bc::Neg | Bc::FNeg => {
                let x = Self::reg(st, a)?;
                let v = match self.as_float(act, st, x, pc)? {
                    Some(f) => {
                        let m = self.emit(Op::F64(-1.0), Rep::F64);
                        self.emit(Op::Float(FloatOp::Mul, f, m), Rep::F64)
                    }
                    None => self.helper_call(act, st, Helper::Unary(j8framework::UnaryOp::Neg), &[x], pc),
                };
                Self::set_reg(st, d, v)?;
            }
            Bc::Not => {
                let x = Self::reg(st, a)?;
                let v = match self.as_int(act, st, x, pc)? {
                    Some(i) => {
                        let m = self.int(-1);
                        self.emit(Op::Int(IntOp::Xor, i, m, None), Rep::I32)
                    }
                    None => self.helper_call(act, st, Helper::Unary(j8framework::UnaryOp::BitNot), &[x], pc),
                };
                Self::set_reg(st, d, v)?;
            }
            Bc::Seq | Bc::Sne | Bc::LooseEq | Bc::Slt | Bc::Sle | Bc::Sgt | Bc::Sge => {
                let (l, r) = (Self::reg(st, a)?, Self::reg(st, b)?);
                let (cmp, negate) = Self::compare_op(op).ok_or(Reject::Unsupported)?;
                let v = self.comparison(act, st, cmp, negate, l, r, pc)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::JumpIfEq | Bc::JumpIfNe | Bc::JumpIfLt | Bc::JumpIfLe | Bc::JumpIfGt | Bc::JumpIfGe | Bc::JumpIfNotLt | Bc::JumpIfNotLe | Bc::JumpIfNotGt | Bc::JumpIfNotGe => {
                let (l, r) = (Self::reg(st, a)?, Self::reg(st, b)?);
                let (cmp, negate) = Self::compare_op(op).ok_or(Reject::Unsupported)?;
                // A negated compare branches on the compare being false: no `not`.
                let flag = self.comparison(act, st, cmp, false, l, r, pc)?;
                return Ok(Flow::Branch(flag, branch_to, !negate));
            }
            Bc::JumpIfEqImm
            | Bc::JumpIfNeImm
            | Bc::JumpIfLtImm
            | Bc::JumpIfLeImm
            | Bc::JumpIfGtImm
            | Bc::JumpIfGeImm
            | Bc::JumpIfNotLtImm
            | Bc::JumpIfNotLeImm
            | Bc::JumpIfNotGtImm
            | Bc::JumpIfNotGeImm => {
                let l = Self::reg(st, a)?;
                let r = self.int(i32::from(b.cast_signed()));
                let (cmp, negate) = Self::compare_op(op).ok_or(Reject::Unsupported)?;
                // A negated compare branches on the compare being false: no `not`.
                let flag = self.comparison(act, st, cmp, false, l, r, pc)?;
                return Ok(Flow::Branch(flag, branch_to, !negate));
            }
            Bc::Jump => return Ok(Flow::Jump(branch_to)),
            Bc::JumpLong => return Ok(Flow::Jump(target(i64::from(w.imm32().cast_signed())))),
            Bc::JumpLoop => {
                self.charge(st);
                let fs = self.state(act, st, branch_to);
                self.emit(Op::Poll(fs), Rep::None);
                return Ok(Flow::Loop(branch_to));
            }
            Bc::LoopInc => {
                let x = Self::reg(st, a)?;
                let one = self.int(1);
                let v = self.arith(act, st, BinaryOp::Add, x, one, pc)?;
                Self::set_reg(st, a, v)?;
                let limit = Self::reg(st, b)?;
                let more = self.compare(act, st, CompareOp::Lt, v, limit, pc)?;
                return Ok(Flow::LoopIf(more, branch_to));
            }
            Bc::JumpIfTrue | Bc::JumpIfFalse => {
                let x = Self::reg(st, a)?;
                let flag = self.truthy(st, x);
                return Ok(Flow::Branch(flag, branch_to, op == Bc::JumpIfTrue));
            }
            Bc::JumpIfUndefined | Bc::JumpIfNotUndefined | Bc::JumpIfNull | Bc::JumpIfNotNull => {
                let x = Self::reg(st, a)?;
                let bits = if matches!(op, Bc::JumpIfNull | Bc::JumpIfNotNull) { ValueBits::NULL } else { ValueBits::UNDEFINED };
                let eq = self.is_word(x, bits);
                return Ok(Flow::Branch(eq, branch_to, matches!(op, Bc::JumpIfUndefined | Bc::JumpIfNull)));
            }
            Bc::JumpIfNullish | Bc::JumpIfNotNullish => {
                let x = Self::reg(st, a)?;
                let flag = self.nullish(x);
                return Ok(Flow::Branch(flag, branch_to, op == Bc::JumpIfNullish));
            }
            Bc::TestNull | Bc::TestUndefined => {
                let x = Self::reg(st, a)?;
                let v = self.is_word(x, if op == Bc::TestNull { ValueBits::NULL } else { ValueBits::UNDEFINED });
                Self::set_reg(st, d, v)?;
            }
            Bc::ToBoolean | Bc::LogicalNot => {
                let x = Self::reg(st, a)?;
                let f = self.truthy(st, x);
                let v = if op == Bc::LogicalNot { self.not(f) } else { f };
                Self::set_reg(st, d, v)?;
            }
            Bc::ToNumber | Bc::ToNumeric => {
                let x = Self::reg(st, a)?;
                let v = match self.g.rep(x) {
                    Rep::I32 | Rep::F64 => x,
                    _ => match self.as_float(act, st, x, pc)? {
                        Some(f) => f,
                        None if op == Bc::ToNumeric => self.helper_call(act, st, Helper::ToNumeric, &[x], pc),
                        None => self.helper_call(act, st, Helper::Unary(j8framework::UnaryOp::Plus), &[x], pc),
                    },
                };
                Self::set_reg(st, d, v)?;
            }
            Bc::TypeOf => {
                let x = Self::reg(st, a)?;
                let v = self.helper_call(act, st, Helper::Unary(j8framework::UnaryOp::Typeof), &[x], pc);
                Self::set_reg(st, d, v)?;
            }
            Bc::InstanceOf => {
                let (l, r) = (Self::reg(st, a)?, Self::reg(st, b)?);
                let v = self.helper_call(act, st, Helper::InstanceOf, &[l, r], pc);
                Self::set_reg(st, d, v)?;
            }
            Bc::GetKeyed => {
                let (o, k) = (Self::reg(st, a)?, Self::reg(st, b)?);
                let v = self.helper_call(act, st, Helper::GetKeyed, &[o, k], pc);
                Self::set_reg(st, d, v)?;
            }
            Bc::SetKeyed | Bc::SetKeyedSloppy => {
                let (o, k, v) = (Self::reg(st, a)?, Self::reg(st, b)?, Self::reg(st, d)?);
                self.helper_call(act, st, Helper::SetKeyed(op == Bc::SetKeyed), &[o, k, v], pc);
            }
            Bc::Return => {
                let v = Self::reg(st, a)?;
                if act.caller.is_some() {
                    let v = match Self::construct_of(act, st) {
                        Some((_, this)) if self.const_word(v) == Some(ValueBits::UNDEFINED) => this,
                        Some(_) if !(Self::is_virtual(st, v) || self.g.rep(v) == Rep::Ptr) => return Err(Reject::Unsupported),
                        _ => v,
                    };
                    let b = self.cur.expect("a live block");
                    self.g.push(b, Op::Jump(u32::MAX), Rep::None);
                    self.cur = None;
                    act.rets.push((b, v, st.clone()));
                    return Ok(Flow::End);
                }
                let w = self.real(st, v);
                self.flush(st);
                self.charge(st);
                self.emit(Op::Return(w, u32::try_from(pc).unwrap_or(0)), Rep::None);
                self.cur = None;
                return Ok(Flow::End);
            }
            Bc::CheckHole => {
                let v = Self::reg(st, d)?;
                if self.g.rep(v) == Rep::Word && !Self::is_virtual(st, v) {
                    let fs = self.state(act, st, pc);
                    match self.const_word(v) {
                        Some(ValueBits::UNINIT) => {
                            self.emit(Op::Deopt(fs), Rep::None);
                            self.cur = None;
                            return Ok(Flow::End);
                        }
                        Some(_) => {}
                        None => {
                            self.emit(Op::CheckNotHole(v, fs), Rep::None);
                        }
                    }
                }
            }
            Bc::LoadContext => {
                let r = Self::reg(st, a)?;
                let c = self.ctx_ptr(r);
                Self::replace(st, r, c);
                let v = self.load_slot(act, st, c, Self::env_index(b), pc);
                Self::set_reg(st, d, v)?;
            }
            Bc::StoreContext => {
                let r = Self::reg(st, a)?;
                let c = self.ctx_ptr(r);
                Self::replace(st, r, c);
                let v = Self::reg(st, d)?;
                self.store_slot(act, st, c, Self::env_index(b), v, pc);
            }
            Bc::ContextUp => {
                let r = Self::reg(st, a)?;
                let c = self.ctx_ptr(r);
                let up = self.context_up(c, b);
                Self::set_reg(st, d, up)?;
            }
            Bc::ContextOf => {
                let f = Self::reg(st, a)?;
                let p = self.object(act, st, f, pc);
                let c = self.closure_env_on(st, p);
                Self::set_reg(st, d, c)?;
            }
            Bc::NewFunctionContext | Bc::NewBlockContext => {
                if op == Bc::NewFunctionContext && act.js().extension() {
                    return Err(Reject::Unsupported);
                }
                let k = usize::from(b);
                let (shape, n) = match act.js().scope(k) {
                    Some(s) => (s.shape, u32::try_from(s.slots).unwrap_or(0)),
                    None if op == Bc::NewFunctionContext => (act.js().function_scope().ok_or(Reject::Unsupported)?, 0),
                    None => return Err(Reject::Unsupported),
                };
                let parent = Self::reg(st, a)?;
                let parent = self.word_of(parent);
                let v = self.emit(Op::Call(Helper::CreateContext(shape, n), vec![parent], None), Rep::Word);
                Self::set_reg(st, d, v)?;
            }
            Bc::NewClosure => {
                let r = Self::reg(st, a)?;
                let c = self.ctx_ptr(r);
                Self::replace(st, r, c);
                let parent = self.word_of(c);
                let f = self.emit(Op::Call(Helper::CreateClosure(act.id, u32::from(b)), vec![parent], None), Rep::Word);
                st.heap.known.push(Fact::Env(f, c));
                Self::set_reg(st, d, f)?;
            }
            Bc::NewObject => {
                let v = self.object_literal(act, st, w.imm32() as usize)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::NewObjectEmpty => {
                let proto = self.emit(Op::CtxField(Ctx::OBJECT_PROTO), Rep::Ptr);
                let id = self.emit(Op::Word(0), Rep::Ptr);
                st.heap.objs.push((id, VObj { proto, shape: None, fields: Vec::new() }));
                Self::set_reg(st, d, id)?;
            }
            Bc::NewRegExp => {
                let fs = self.state(act, st, pc);
                let v = self.emit(Op::Call(Helper::RegExpLiteral(act.id, u32::from(b), u32::from(a)), vec![], Some(fs)), Rep::Word);
                Self::set_reg(st, d, v)?;
            }
            Bc::LoadNewTarget => {
                let v = Self::construct_of(act, st).map_or(self.undef, |(nt, _)| nt);
                Self::set_reg(st, d, v)?;
            }
            Bc::LoadGlobal | Bc::LoadGlobalTypeof => {
                let v = self.global(act, st, w.imm32() as usize, pc, op == Bc::LoadGlobalTypeof)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::StoreGlobal | Bc::StoreGlobalSloppy => {
                let v = Self::reg(st, d)?;
                self.store_global(act, st, w.imm32() as usize, v, pc);
            }
            Bc::GetNamed => {
                let obj = Self::reg(st, a)?;
                let v = self.get_named(act, st, obj, usize::from(b), pc)?;
                Self::set_reg(st, d, v)?;
            }
            Bc::SetNamed | Bc::SetNamedSloppy | Bc::DefineNamed => {
                let (obj, v) = (Self::reg(st, a)?, Self::reg(st, d)?);
                let store = match op {
                    Bc::SetNamed => Store::Strict,
                    Bc::SetNamedSloppy => Store::Sloppy,
                    _ => Store::Define,
                };
                self.set_named(act, st, obj, usize::from(b), v, store, pc)?;
            }
            Bc::Call | Bc::CallNamed | Bc::CallGlobal | Bc::Construct => {
                let (argc, base) = (usize::from(a), b);
                let dest = if matches!(op, Bc::Call | Bc::Construct) { d } else { base };
                // Look the callee up first: that may materialize a virtual receiver or argument and so rewrite the
                // window's registers, which are read only afterwards.
                match op {
                    Bc::CallNamed => {
                        let this = Self::reg(st, base + 1)?;
                        let callee = self.get_named(act, st, this, usize::from(d), pc)?;
                        let callee = self.real(st, callee);
                        Self::set_reg(st, base, callee)?;
                    }
                    Bc::CallGlobal => {
                        let callee = self.global(act, st, usize::from(d), pc, false)?;
                        Self::set_reg(st, base, callee)?;
                        Self::set_reg(st, base + 1, self.undef)?;
                    }
                    _ => {}
                }
                let args = (0..argc).map(|i| Self::reg(st, base + 2 + u16::try_from(i).unwrap_or(0))).collect::<R<Vec<V>>>()?;
                let (callee, this) = (Self::reg(st, base)?, Self::reg(st, base + 1)?);
                let v = if op == Bc::Construct { self.construct(act, st, callee, this, args, pc, dest)? } else { self.call(act, st, callee, this, args, pc, dest)? };
                if self.cur.is_none() {
                    return Ok(Flow::End);
                }
                Self::set_reg(st, dest, v)?;
            }
            _ => return Err(Reject::Unsupported),
        }
        Ok(Flow::Next)
    }

    fn not(&mut self, flag: V) -> V {
        let z = self.emit(Op::I32(0), Rep::Bool);
        self.emit(Op::CmpInt(Cond::Eq, flag, z), Rep::Bool)
    }

    fn env_index(slot: u16) -> u32 {
        u32::from(slot).saturating_sub(j8bytecode::Context::MIN_SLOTS)
    }

    /// Global `#name`, read by the instruction at `pc` through its global feedback.
    /// Whether the function stores the global `name`.
    fn stores(&mut self, act: &Act<'e>, name: usize) -> bool {
        let f = act.js();
        let all = self.stores.entry(act.id.0).or_insert_with(|| {
            let stores = (0..f.len()).map(|pc| f.insn(pc)).filter(|w| matches!(w.op(), Some(Bc::StoreGlobal | Bc::StoreGlobalSloppy)));
            Rc::new(stores.map(|w| String::from(f.name(w.imm32() as usize))).collect())
        });
        all.contains(f.name(name))
    }

    /// Where the global that the instruction at `pc` names lies, by its feedback: an address and an offset, and whether it
    /// can be written. The shapes of the objects that hold globals are checked.
    fn global_cell(&mut self, act: &Act<'e>, st: &St, name: usize, pc: usize) -> Option<(V, i32, bool)> {
        if self.hint(act.id, pc) & HINT_GENERIC != 0 {
            return None;
        }
        let fb = act.js().global(pc)?;
        let path = if fb.slot < Layout::INLINE_PROPS { None } else { Some((self.js().realm.paths)(fb.global.is_some(), fb.slot)?) };
        if self.log {
            std::eprintln!("global {} slot {} in global {} path {:?}", act.js().name(name), fb.slot, fb.global.is_some(), path);
        }
        let mut holder = self.emit(Op::CtxField(Ctx::SCRIPT_SCOPE), Rep::Ptr);
        self.keep(fb.scope);
        let fs = self.state(act, st, pc);
        self.emit(Op::CheckShape(holder, fb.scope, fs), Rep::None);
        if fb.global.is_some() {
            holder = self.emit(Op::CtxField(Ctx::GLOBAL), Rep::Ptr);
            self.keep(fb.global);
            self.emit(Op::CheckShape(holder, fb.global, fs), Rep::None);
        }
        let Some(path) = path else { return Some((holder, Self::prop_off(fb.slot), fb.writable)) };
        let mut p = self.emit(Op::LoadPtr(holder, Self::off(Layout::OBJECT_STORE)), Rep::Ptr);
        let head = self.emit(Op::LoadRaw(p, 0), Rep::Word);
        let want = self.word(path.head as u64);
        let same = self.emit(Op::CmpWord(Cond::Eq, head, want), Rep::Bool);
        self.emit(Op::Check(same, true, fs), Rep::None);
        for k in &path.kids {
            p = self.emit(Op::LoadPtr(p, Self::off(*k)), Rep::Ptr);
        }
        Some((p, Self::off(path.cell), fb.writable))
    }

    fn global_stored(&mut self, st: &mut St) {
        self.emit(Op::GlobalStored, Rep::None);
        st.heap.known.retain(|f| !matches!(f, Fact::Global(..)));
    }

    fn store_global(&mut self, act: &Act<'e>, st: &mut St, name: usize, v: V, pc: usize) {
        let v = self.materialize(st, v, None);
        match self.global_cell(act, st, name, pc) {
            Some((base, off, true)) => {
                let w = self.word_of(v);
                self.emit(Op::StoreCell(base, off, w), Rep::None);
                Self::stored(st);
                self.global_stored(st);
            }
            _ => {
                self.flush(st);
                let w = self.word_of(v);
                let fs = self.state(act, st, pc);
                self.emit(Op::Call(Helper::StoreGlobal(act.id, u32::try_from(pc).unwrap_or(0)), vec![w], Some(fs)), Rep::None);
                Self::forget(st);
                // A setter may have run, or the store been to a binding that keeps something else.
                return;
            }
        }
        st.heap.known.push(Fact::Global(act.id.0, u32::try_from(name).unwrap_or(0), v));
    }

    fn global(&mut self, act: &Act<'e>, st: &mut St, name: usize, pc: usize, typeof_: bool) -> R<V> {
        if self.hint(act.id, pc) & HINT_GENERIC == 0 {
            let nk = u32::try_from(name).unwrap_or(0);
            if let Some(v) = st.heap.known.iter().find_map(|f| match f {
                Fact::Global(func, k, v) if *func == act.id.0 && *k == nk => Some(*v),
                _ => None,
            }) {
                return Ok(v);
            }
            // A cached value is good until some global is stored: in a function that stores this one, never for long.
            if !typeof_ && !self.stores(act, name) {
                let k = u32::try_from(self.g.globals.len()).unwrap_or(0);
                self.g.globals.push((act.id, nk, u32::try_from(pc).unwrap_or(0)));
                let fs = self.state(act, st, pc);
                let v = self.emit(Op::Global(k, None, fs), Rep::Word);
                st.heap.known.push(Fact::Global(act.id.0, nk, v));
                return Ok(v);
            }
        }
        if !typeof_ && let Some((base, off, _)) = self.global_cell(act, st, name, pc) {
            let v = self.emit(Op::LoadWord(base, off), Rep::Word);
            return Ok(self.guard_lazy(act, st, v, act.js().name(name), pc));
        }
        if self.log {
            std::eprintln!("global {} slow (feedback {})", act.js().name(name), act.js().global(pc).is_some());
        }
        self.flush(st);
        let fs = self.state(act, st, pc);
        let v = self.emit(Op::Call(Helper::LoadGlobal(act.id, u32::try_from(pc).unwrap_or(0), typeof_), vec![], Some(fs)), Rep::Word);
        Self::forget(st);
        Ok(v)
    }

    fn object_literal(&mut self, act: &Act<'e>, st: &mut St, k: usize) -> R<V> {
        let Some(Constant::Object(b)) = act.js().constant(k) else { return Err(Reject::Unsupported) };
        let shape = act.js().literal_shape(k);
        let consts: Option<Vec<u64>> = b
            .properties
            .iter()
            .map(|(_, v)| match v {
                None => Some(ValueBits::UNDEFINED),
                Some(LiteralValue::Number(x)) => Some(if x.is_nan() { ValueBits::CANONICAL_NAN } else { x.to_bits() }),
                Some(LiteralValue::Bool(b)) => Some(if *b { ValueBits::TRUE } else { ValueBits::FALSE }),
                Some(LiteralValue::Null) => Some(ValueBits::NULL),
                Some(LiteralValue::Undefined) => Some(ValueBits::UNDEFINED),
                _ => None,
            })
            .collect();
        if let Some(consts) = consts
            && (b.properties.is_empty() || shape.is_some())
        {
            self.keep(shape);
            let proto = self.emit(Op::CtxField(Ctx::OBJECT_PROTO), Rep::Ptr);
            let fields = consts.into_iter().map(|w| self.word(w)).collect();
            let id = self.emit(Op::Word(0), Rep::Ptr);
            st.heap.objs.push((id, VObj { proto, shape: if b.properties.is_empty() { None } else { shape }, fields }));
            return Ok(id);
        }
        Ok(self.emit(Op::Call(Helper::ObjectLiteral(act.id, u32::try_from(k).unwrap_or(0)), vec![], None), Rep::Word))
    }
}

pub(super) enum Flow {
    Next,
    Jump(usize),
    Branch(V, usize, bool),
    Loop(usize),
    /// A loop's back edge taken when the flag is set (`LoopInc`).
    LoopIf(V, usize),
    /// A jump table on an `i32`: where each run of values, from its first on (unsigned), goes.
    Switch(V, Vec<(u32, usize)>),
    End,
}

/// The graphs of a WebAssembly function: entered by a call and, when it has loops, at the loop header `WasmCtx::osr`
/// names. `None` when it has an instruction machine code cannot run.
pub fn wasm_graphs(f: &WasmJitFunction<'_>, log: bool) -> Option<Vec<Graph>> {
    let f = Wasm::new(f);
    if f.len() == 0 {
        return None;
    }
    let kinds: &[Kind] = if f.has_loops() { &[Kind::Enter, Kind::Osr(0)] } else { &[Kind::Enter] };
    kinds.iter().map(|&kind| Builder::rounds(Source::Wasm(&f), kind, log).ok().map(|b| b.graph)).collect()
}
