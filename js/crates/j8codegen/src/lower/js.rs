//! The nodes of a JavaScript function's graph: speculation, values and the runtime.
//!
//! A check that fails goes to an exit: a block at the end of the function that leaves its number in `Shared::exit`. The
//! values of its frame state are then stored in `Shared::buf` and the runtime is called, which rebuilds the
//! interpreter's frames. There are as many exits as checks and each has all that is live, so they share that code: the
//! values are stored in one order, the newest first, and exits that agree on the older ones go on together (`Saves`). No collection runs below machine
//! code, so nothing says where values are at a call.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use j8framework::{Layout, Value, ValueBits};
use j8ir::{ARGS_WORDS, B, BUF_WORDS, Cond, FloatOp, Fs, Graph, Helper, IntOp, Kind, OBJECT_TAG, Op, Rep, STRING_TAG, Shared, Slot, V};

use super::{Lower, Lowering};
use crate::codegen::{Exit, Generated, RETURNED, Reason};

/// What a JavaScript function's machine code is compiled against.
pub struct Host<'a> {
    pub kind: Kind,
    /// The runtime's functions, by address: `deopt(ctx, frame)`, `poll(ctx)`, `helper(ctx, id, a, b, c, d)` and
    /// `enter(ctx, frame)`, called when the frame is below `Shared::stack_floor`: not 0 when it is too deep.
    pub deopt: u64,
    pub poll: u64,
    pub helper: u64,
    pub enter: u64,
    /// The cache of each `Op::Global`: an epoch and a value.
    pub globals: &'a [u64],
    /// Where to call each target of `Op::CallJit`.
    pub targets: &'a [u64],
    /// The number of the first exit and of the first helper call.
    pub first: u64,
}

impl Host<'_> {
    /// The most arguments `Op::CallJit` passes; the callee takes the context, itself, `this` and these.
    const ARGS: usize = 3;
    /// The operands `helper` takes in registers.
    const HELPER_ARGS: usize = 4;

    fn native(&self) -> bool {
        matches!(self.kind, Kind::Native(_))
    }

    /// The words the function takes: a native entry the context, the callee, `this` and the arguments; the others the
    /// context, the frame's window and its header.
    fn words(&self) -> usize {
        if self.native() { 3 + Self::ARGS } else { 3 }
    }

    /// The argument an entry value arrives in.
    pub(super) fn argument(&self, op: &Op) -> Option<usize> {
        match op {
            Op::Callee if self.native() => Some(1),
            Op::Param(i) if self.native() => Some(2 + (*i as usize).min(Self::ARGS)),
            _ => None,
        }
    }
}

/// The values the exits store, as a tree: a path from the root is the values of some exit from its oldest on, each in the
/// word of its depth.
#[derive(Default)]
struct Saves {
    nodes: Vec<Save>,
    find: BTreeMap<(Option<usize>, V), usize>,
}

struct Save {
    value: V,
    slot: usize,
    older: Option<usize>,
    /// How many ways lead here: the exits whose newest value this is and the next newer values.
    ways: usize,
}

impl Saves {
    /// Adds an exit that stores `values`, oldest first; its newest.
    fn add(&mut self, values: &[V]) -> Option<usize> {
        let mut at = None;
        for (slot, &value) in values.iter().enumerate() {
            let nodes = &mut self.nodes;
            let node = *self.find.entry((at, value)).or_insert_with(|| {
                if let Some(older) = at {
                    let older: &mut Save = &mut nodes[older];
                    older.ways += 1;
                }
                nodes.push(Save { value, slot, older: at, ways: 0 });
                nodes.len() - 1
            });
            at = Some(node);
        }
        if let Some(newest) = at {
            self.nodes[newest].ways += 1;
            self.ends(newest);
        }
        at
    }

    /// An exit goes to `node` by name.
    fn ends(&mut self, node: usize) {
        self.nodes[node].ways = self.nodes[node].ways.max(2);
    }

    /// The blocks: the value each starts with, and that one and the older ones only it leads to.
    fn blocks(&self) -> impl Iterator<Item = (usize, impl Iterator<Item = usize>)> {
        let first = |n: &usize| self.nodes[*n].ways != 1;
        (0..self.nodes.len()).filter(first).map(move |n| {
            let older = core::iter::successors(self.nodes[n].older, |&m| self.nodes[m].older).take_while(move |m| !first(m));
            (n, core::iter::once(n).chain(older))
        })
    }
}

impl<'g> Lower<'g> {
    /// The `llvm.func @name` of a JavaScript function's graph, and its exits and helper calls (with no code yet).
    pub fn js(name: &str, g: &'g Graph, host: &'g Host<'g>) -> Lowering<(String, Generated)> {
        let mut me = Lower::new(g, Some(host));
        me.head(name, host.words());
        if host.native() {
            let one = me.int(Rep::I64, 1);
            let p = me.temp(&format!("llvm.alloca {one} x i64 : (i64) -> !llvm.ptr"));
            let _ = writeln!(me.out, "    %frame = llvm.ptrtoint {p} : !llvm.ptr to i64");
        }
        me.blocks()?;
        me.leave(host)?;
        me.out.push_str("  }\n");
        Ok((me.out, me.gen_))
    }

    fn host(&self) -> Lowering<&'g Host<'g>> {
        self.host.ok_or_else(|| "a node of JavaScript in a WebAssembly function".into())
    }

    // ---- types ----

    /// `v` as a 64-bit word: a number as its bits (an `i32` sign-extended), a flag as 0 / 1.
    fn word(&mut self, v: V) -> String {
        let x = self.name(v);
        match self.g.rep(v) {
            Rep::I32 => self.temp(&format!("llvm.sext {x} : i32 to i64")),
            Rep::Bool => self.temp(&format!("llvm.zext {x} : i1 to i64")),
            Rep::F64 => self.temp(&format!("llvm.bitcast {x} : f64 to i64")),
            _ => x,
        }
    }

    fn i32(&mut self, v: V) -> String {
        let x = self.name(v);
        match self.g.rep(v) {
            Rep::I32 => x,
            Rep::Bool => self.temp(&format!("llvm.zext {x} : i1 to i32")),
            _ => {
                let w = self.word(v);
                self.temp(&format!("llvm.trunc {w} : i64 to i32"))
            }
        }
    }

    fn f64(&mut self, v: V) -> String {
        let x = self.name(v);
        match self.g.rep(v) {
            Rep::F64 => x,
            Rep::I32 => self.temp(&format!("llvm.sitofp {x} : i32 to f64")),
            _ => {
                let w = self.word(v);
                self.temp(&format!("llvm.bitcast {w} : i64 to f64"))
            }
        }
    }

    fn flag(&mut self, v: V) -> String {
        if self.g.rep(v) == Rep::Bool {
            return self.name(v);
        }
        let w = self.word(v);
        self.icmp64("ne", &w, 0)
    }

    /// `v` where a value of type `rep` is wanted.
    pub(super) fn typed(&mut self, v: V, rep: Rep) -> String {
        match rep {
            _ if self.g.rep(v) == rep => self.name(v),
            Rep::I32 => self.i32(v),
            Rep::F64 => self.f64(v),
            Rep::Bool => self.flag(v),
            _ => self.word(v),
        }
    }

    /// `v` as a JavaScript value.
    fn boxed(&mut self, v: V) -> String {
        match self.g.rep(v) {
            Rep::I32 => {
                let f = self.f64(v);
                self.temp(&format!("llvm.bitcast {f} : f64 to i64"))
            }
            Rep::Bool => {
                let w = self.word(v);
                let f = self.int(Rep::I64, ValueBits::FALSE);
                self.temp(&format!("llvm.add {f}, {w} : i64"))
            }
            _ => self.word(v),
        }
    }

    // ---- text ----

    fn define(&mut self, v: V, text: &str) {
        let _ = writeln!(self.out, "    %v{v} = {text}");
    }

    /// `v` is the word `text` computes.
    fn define_word(&mut self, v: V, text: &str) {
        match self.g.rep(v) {
            Rep::None => {
                self.temp(text);
            }
            Rep::F64 => {
                let w = self.temp(text);
                self.define(v, &format!("llvm.bitcast {w} : i64 to f64"));
            }
            Rep::I32 => {
                let w = self.temp(text);
                self.define(v, &format!("llvm.trunc {w} : i64 to i32"));
            }
            Rep::Bool => {
                let w = self.temp(text);
                let z = self.int(Rep::I64, 0);
                self.define(v, &format!("llvm.icmp \"ne\" {w}, {z} : i64"));
            }
            _ => self.define(v, text),
        }
    }

    fn label(&mut self) -> String {
        self.temps += 1;
        format!("^l{}", self.temps)
    }

    fn start(&mut self, label: &str) {
        let _ = writeln!(self.out, "  {label}:");
    }

    /// Writes blocks out of the way of the hot ones.
    fn aside(&mut self, f: impl FnOnce(&mut Self) -> Lowering<()>) -> Lowering<()> {
        let hot = core::mem::take(&mut self.out);
        let r = f(self);
        let cold = core::mem::replace(&mut self.out, hot);
        self.tail.push_str(&cold);
        r
    }

    fn icmp64(&mut self, p: &str, a: &str, b: u64) -> String {
        let k = self.int(Rep::I64, b);
        self.temp(&format!("llvm.icmp \"{p}\" {a}, {k} : i64"))
    }

    fn icmp32(&mut self, p: &str, a: &str, b: i32) -> String {
        let k = self.int(Rep::I32, u64::from(b.cast_unsigned()));
        self.temp(&format!("llvm.icmp \"{p}\" {a}, {k} : i32"))
    }

    fn load(&mut self, base: &str, off: usize, ty: &str) -> Lowering<String> {
        let off = i32::try_from(off).map_err(|_| "an offset out of range")?;
        let p = self.pointer(base, off);
        Ok(self.temp(&format!("llvm.load {p} : !llvm.ptr -> {ty}")))
    }

    pub(super) fn shared(&mut self, field: i32) -> String {
        let p = self.pointer(Self::CONTEXT, field);
        self.temp(&format!("llvm.load {p} : !llvm.ptr -> i64"))
    }

    pub(super) fn set_shared(&mut self, field: i32, w: &str) {
        let p = self.pointer(Self::CONTEXT, field);
        self.stmt(&format!("llvm.store {w}, {p} : i64, !llvm.ptr"));
    }

    fn untag_text(&mut self, x: &str) -> String {
        let m = self.int(Rep::I64, ValueBits::PAYLOAD);
        format!("llvm.and {x}, {m} : i64")
    }

    fn untag(&mut self, x: &str) -> String {
        let text = self.untag_text(x);
        self.temp(&text)
    }

    /// The text of a call of the function at `address`.
    fn call_text(&mut self, address: u64, args: &[String]) -> String {
        let f = self.int(Rep::I64, address);
        let p = self.pointer(&f, 0);
        format!("llvm.call {p}({}) : !llvm.ptr, ({}) -> i64", args.join(", "), alloc::vec!["i64"; args.len()].join(", "))
    }

    // ---- exits ----

    fn exit(&mut self, fs: Fs, reason: Reason) -> usize {
        let hint = self.g.hoisted.iter().find(|(v, _)| *v == self.cur).map(|(_, f)| *f);
        let exits = &mut self.gen_.exits;
        exits.iter().position(|e| e.fs == fs && e.reason == reason && e.hint == hint).unwrap_or_else(|| {
            exits.push(Exit { fs, reason, op: self.cur, hint });
            exits.len() - 1
        })
    }

    /// Goes to an exit when the `i1` `c` is set.
    fn exit_if(&mut self, c: &str, fs: Fs, reason: Reason) {
        let i = self.exit(fs, reason);
        let stay = self.label();
        self.stmt(&format!("llvm.cond_br {c}, ^x{i}, {stay}"));
        self.start(&stay);
    }

    /// Exits when a callback left an exception.
    fn pending(&mut self, fs: Fs) {
        let p = self.shared(Shared::PENDING);
        let threw = self.icmp64("ne", &p, 0);
        self.exit_if(&threw, fs, Reason::Throw);
    }

    /// The blocks of the exits, of what they store, and the one that leaves.
    fn leave(&mut self, host: &Host<'_>) -> Lowering<()> {
        if self.gen_.exits.is_empty() {
            return Ok(());
        }
        let mut saves = Saves::default();
        for i in 0..self.gen_.exits.len() {
            let mut values = self.state_values(self.gen_.exits[i].fs);
            values.retain(|&v| self.g.rep(v) != Rep::None && !matches!(self.g.op(v), Op::I32(_) | Op::F64(_) | Op::Word(_)));
            values.sort_unstable();
            values.dedup();
            if values.len() > BUF_WORDS {
                return Err("a frame state with too many values".into());
            }
            let at = saves.add(&values);
            self.gen_.values.push(values.into_iter().zip(0..).collect());
            self.start(&format!("^x{i}"));
            let id = self.int(Rep::I64, host.first + i as u64);
            self.set_shared(Shared::EXIT, &id);
            self.stmt(&format!("llvm.br {}", Self::save(at)));
        }
        for (first, run) in saves.blocks() {
            self.start(&Self::save(Some(first)));
            let mut next = None;
            for n in run {
                let node = &saves.nodes[n];
                let w = self.word(node.value);
                self.set_shared(Shared::BUF + Self::words(node.slot)?, &w);
                next = node.older;
            }
            self.stmt(&format!("llvm.br {}", Self::save(next)));
        }
        self.start(&Self::save(None));
        let frame = if host.native() { String::from("%frame") } else { self.int(Rep::I64, 0) };
        let call = self.call_text(host.deopt, &[Self::CONTEXT.into(), frame]);
        let r = self.temp(&call);
        self.stmt(&format!("llvm.return {r} : i64"));
        Ok(())
    }

    /// The block that stores value `at` of `Saves` and the older ones, or that leaves when there are none.
    fn save(at: Option<usize>) -> String {
        at.map_or_else(|| "^leave".into(), |n| format!("^s{n}"))
    }

    fn words(n: usize) -> Lowering<i32> {
        i32::try_from(n * 8).map_err(|_| "an offset out of range".into())
    }

    fn state_values(&self, fs: Fs) -> Vec<V> {
        let st = &self.g.states[fs as usize];
        let mut out = Vec::new();
        let mut add = |s: &Slot| {
            if let Slot::Value(v) = s {
                out.push(*v);
            }
        };
        for fr in &st.frames {
            fr.regs.iter().for_each(&mut add);
            if let Some((a, b)) = &fr.construct {
                add(a);
                add(b);
            }
        }
        for o in &st.objects {
            add(&Slot::Value(o.proto));
            o.fields.iter().for_each(&mut add);
        }
        for (c, _, s) in &st.writes {
            add(&Slot::Value(*c));
            add(s);
        }
        out
    }

    // ---- nodes ----

    pub(super) fn js_node(&mut self, v: V) -> Lowering<()> {
        let host = self.host()?;
        let g = self.g;
        match g.op(v) {
            Op::Callee => return if host.native() { Ok(()) } else { Err("the callee outside a native entry".into()) },
            Op::Param(i) => {
                if !host.native() {
                    // The window holds the frame's registers; the header starts with new.target and the constructed `this`.
                    let i = *i as usize;
                    let (base, at) = if i < g.entry_regs { ("%a1", i) } else { ("%a2", i - g.entry_regs) };
                    let p = self.pointer(base, Self::words(at)?);
                    self.define_word(v, &format!("llvm.load {p} : !llvm.ptr -> i64"));
                }
            }
            Op::I32(x) if g.rep(v) == Rep::Bool => self.define(v, &format!("llvm.mlir.constant({}) : i1", *x != 0)),
            Op::I32(x) => self.define(v, &Self::int_text(Rep::I32, u64::from(x.cast_unsigned()))),
            Op::F64(x) => {
                let i = self.int(Rep::I64, x.to_bits());
                self.define(v, &format!("llvm.bitcast {i} : i64 to f64"));
            }
            Op::Word(w) => self.define_word(v, &Self::int_text(Rep::I64, *w)),
            Op::CtxField(off) => {
                let p = self.pointer(Self::CONTEXT, *off);
                self.define_word(v, &format!("llvm.load {p} : !llvm.ptr -> i64"));
            }
            Op::Int(op, x, y, fs) => self.int_op(v, *op, *x, *y, *fs)?,
            Op::Float(op, x, y) => {
                let (a, b) = (self.f64(*x), self.f64(*y));
                let name = match op {
                    FloatOp::Add => "fadd",
                    FloatOp::Sub => "fsub",
                    FloatOp::Mul => "fmul",
                    FloatOp::Div => "fdiv",
                };
                self.define(v, &format!("llvm.{name} {a}, {b} : f64"));
            }
            Op::IntToFloat(x) => {
                let a = self.i32(*x);
                self.define(v, &format!("llvm.sitofp {a} : i32 to f64"));
            }
            Op::BoxInt(x) => {
                let a = self.i32(*x);
                let f = self.temp(&format!("llvm.sitofp {a} : i32 to f64"));
                self.define(v, &format!("llvm.bitcast {f} : f64 to i64"));
            }
            Op::BoxFloat(x) => {
                let f = self.f64(*x);
                let bits = self.temp(&format!("llvm.bitcast {f} : f64 to i64"));
                let nan = self.temp(&format!("llvm.fcmp \"uno\" {f}, {f} : f64"));
                let canonical = self.int(Rep::I64, ValueBits::CANONICAL_NAN);
                self.define(v, &format!("llvm.select {nan}, {canonical}, {bits} : i1, i64"));
            }
            Op::BoxBool(x) => {
                let c = self.flag(*x);
                let w = self.temp(&format!("llvm.zext {c} : i1 to i64"));
                let f = self.int(Rep::I64, ValueBits::FALSE);
                self.define(v, &format!("llvm.add {f}, {w} : i64"));
            }
            Op::BoxPtr(x, tag) => {
                let x = self.word(*x);
                let tag = self.int(Rep::I64, *tag);
                self.define(v, &format!("llvm.or {x}, {tag} : i64"));
            }
            Op::Untag(x) => {
                let x = self.word(*x);
                let text = self.untag_text(&x);
                self.define(v, &text);
            }
            Op::UnboxInt(x, fs) => {
                let x = self.word(*x);
                let other = self.icmp64("uge", &x, ValueBits::BOXED_MIN);
                self.exit_if(&other, *fs, Reason::Number);
                let f = self.temp(&format!("llvm.bitcast {x} : i64 to f64"));
                self.integral(v, &f, &x, *fs);
            }
            Op::FloatToInt(x, fs) => {
                let f = self.f64(*x);
                let raw = self.temp(&format!("llvm.bitcast {f} : f64 to i64"));
                self.integral(v, &f, &raw, *fs);
            }
            Op::UnboxFloat(x, fs) => {
                let x = self.word(*x);
                let other = self.icmp64("uge", &x, ValueBits::BOXED_MIN);
                self.exit_if(&other, *fs, Reason::Number);
                self.define(v, &format!("llvm.bitcast {x} : i64 to f64"));
            }
            Op::CheckObject(x, fs) => self.tagged(v, *x, OBJECT_TAG, *fs),
            Op::CheckString(x, fs) => self.tagged(v, *x, STRING_TAG, *fs),
            Op::CheckNotHole(x, fs) => {
                let w = self.word(*x);
                let hole = self.icmp64("eq", &w, ValueBits::UNINIT);
                self.exit_if(&hole, *fs, Reason::Hole);
                self.same(v, &w);
            }
            Op::CheckNotLazy(x, fs) => {
                let w = self.word(*x);
                let tag = self.tag(&w);
                let lazy = self.icmp64("eq", &tag, Value::LAZY_TAG);
                self.exit_if(&lazy, *fs, Reason::Shape);
                self.same(v, &w);
            }
            Op::CheckFunc(p, f, fs) => {
                let c = self.callable(*p, Layout::FAST_CLOSURE_TAG.into(), *fs, Reason::Func)?;
                let id = self.load(&c, Layout::FAST_CLOSURE + Layout::CLOSURE_FUNC, "i32")?;
                let other = self.icmp32("ne", &id, f.0.cast_signed());
                self.exit_if(&other, *fs, Reason::Func);
            }
            Op::CheckNative(p, native, fs) => {
                let c = self.callable(*p, Layout::FAST_NATIVE_TAG.into(), *fs, Reason::Shape)?;
                let f = self.load(&c, Layout::FAST_NATIVE_FN, "i64")?;
                let other = self.icmp64("ne", &f, *native);
                self.exit_if(&other, *fs, Reason::Shape);
            }
            Op::CheckShape(p, shape, fs) => {
                let p = self.word(*p);
                let s = self.load(&p, Layout::OBJECT_SHAPE, "i64")?;
                let other = self.icmp64("ne", &s, shape.as_ref().map_or(0, |s| s.id() as u64));
                self.exit_if(&other, *fs, Reason::Shape);
                let class = self.load(&p, Layout::OBJECT_CLASS, "i8")?;
                let class = self.temp(&format!("llvm.zext {class} : i8 to i32"));
                let bit = self.int(Rep::I32, Layout::OBJECT_PLAIN_BIT.into());
                let plain = self.temp(&format!("llvm.and {class}, {bit} : i32"));
                let exotic = self.icmp32("eq", &plain, 0);
                self.exit_if(&exotic, *fs, Reason::Shape);
                if shape.is_none() {
                    let d = self.load(&p, Layout::OBJECT_DICT, "i64")?;
                    let has = self.icmp64("ne", &d, 0);
                    self.exit_if(&has, *fs, Reason::Shape);
                }
            }
            Op::Check(c, expect, fs) => {
                let mut fail = self.flag(*c);
                if *expect {
                    let set = self.temp("llvm.mlir.constant(true) : i1");
                    fail = self.temp(&format!("llvm.xor {fail}, {set} : i1"));
                }
                self.exit_if(&fail, *fs, Reason::Shape);
            }
            Op::CmpInt(c, x, y) if matches!(g.rep(*x), Rep::I32 | Rep::Bool) => {
                let (a, b) = (self.i32(*x), self.i32(*y));
                self.define_flag(v, &format!("llvm.icmp \"{}\" {a}, {b} : i32", Self::signed(*c)));
            }
            Op::CmpInt(c, x, y) | Op::CmpWord(c, x, y) => {
                let (a, b) = (self.word(*x), self.word(*y));
                self.define_flag(v, &format!("llvm.icmp \"{}\" {a}, {b} : i64", Self::signed(*c)));
            }
            Op::CmpFloat(c, x, y) => {
                let (a, b) = (self.f64(*x), self.f64(*y));
                let p = match c {
                    Cond::Lt => "olt",
                    Cond::Le => "ole",
                    Cond::Gt => "ogt",
                    Cond::Ge => "oge",
                    Cond::Eq => "oeq",
                    Cond::Ne => "one",
                };
                self.define_flag(v, &format!("llvm.fcmp \"{p}\" {a}, {b} : f64"));
            }
            Op::LoadWord(base, off) | Op::LoadRaw(base, off) => {
                let base = self.word(*base);
                let p = self.pointer(&base, *off);
                self.define_word(v, &format!("llvm.load {p} : !llvm.ptr -> i64"));
            }
            Op::LoadPtr(base, off) => {
                let base = self.word(*base);
                let p = self.pointer(&base, *off);
                let w = self.temp(&format!("llvm.load {p} : !llvm.ptr -> i64"));
                let text = self.untag_text(&w);
                self.define(v, &text);
            }
            Op::Load32(base, off) => {
                let base = self.word(*base);
                let p = self.pointer(&base, *off);
                let x = self.temp(&format!("llvm.load {p} : !llvm.ptr -> i32"));
                self.define_word(v, &format!("llvm.sext {x} : i32 to i64"));
            }
            Op::StoreCell(base, off, w) => self.store_cell(*base, *off, *w, host)?,
            Op::StoreCellAddr(o, slot) => {
                let o = self.word(*o);
                let s = self.load(&o, Layout::OBJECT_STORE, "i64")?;
                let s = self.untag(&s);
                let k = self.int(Rep::I64, (Layout::STORE_CELLS + (*slot as usize).saturating_sub(Layout::INLINE_PROPS) * Layout::CELL) as u64);
                self.define(v, &format!("llvm.add {s}, {k} : i64"));
            }
            Op::ContextCell(c, i) => {
                let c = self.word(*c);
                let k = *i as usize * Layout::CELL;
                let boxed = self.load(&c, Layout::ENV_BOXED_PTR, "i64")?;
                let at = self.int(Rep::I64, k as u64);
                let boxed = self.temp(&format!("llvm.add {boxed}, {at} : i64"));
                let at = self.int(Rep::I64, (Layout::ENV_INLINE_CELLS + k) as u64);
                let inline = self.temp(&format!("llvm.add {c}, {at} : i64"));
                let tag = self.load(&c, Layout::ENV_TAG, "i8")?;
                let tag = self.temp(&format!("llvm.zext {tag} : i8 to i32"));
                let out = self.icmp32("ne", &tag, Layout::ENV_INLINE_TAG.into());
                self.define(v, &format!("llvm.select {out}, {boxed}, {inline} : i1, i64"));
            }
            Op::Poll(fs) => self.poll(*fs, host)?,
            // The runtime takes the epoch over whenever it is called, and gives out later ones.
            Op::GlobalStored => {
                let epoch = self.shared(Shared::EPOCH);
                let one = self.int(Rep::I64, 1);
                let next = self.temp(&format!("llvm.add {epoch}, {one} : i64"));
                self.set_shared(Shared::EPOCH, &next);
            }
            Op::Enter(fs) => self.enter(*fs, host)?,
            Op::Global(k, _, fs) => self.global(v, *k, *fs, host)?,
            Op::Call(h, args, fs) => self.helper(v, *h, args, *fs, host)?,
            Op::CallJit(k, callee, this, args, fs) => {
                if args.len() > Host::ARGS {
                    return Err("a call with too many arguments".into());
                }
                let mut words: Vec<String> = alloc::vec![Self::CONTEXT.into()];
                for x in [callee, this].into_iter().chain(args) {
                    words.push(self.boxed(*x));
                }
                while words.len() < 3 + Host::ARGS {
                    words.push(self.int(Rep::I64, ValueBits::UNDEFINED));
                }
                let target = *host.targets.get(*k as usize).ok_or("a call to no target")?;
                let call = self.call_text(target, &words);
                self.define_word(v, &call);
                self.pending(*fs);
            }
            Op::Return(w, pc) => {
                let w = self.word(*w);
                let r = if host.native() {
                    w
                } else {
                    self.set_shared(Shared::RET, &w);
                    let pc = self.int(Rep::I64, u64::from(*pc));
                    self.set_shared(Shared::RET_PC, &pc);
                    self.int(Rep::I64, RETURNED.cast_unsigned())
                };
                self.stmt(&format!("llvm.return {r} : i64"));
            }
            Op::Deopt(fs) => {
                let i = self.exit(*fs, Reason::Always);
                self.stmt(&format!("llvm.br ^x{i}"));
            }
            _ => return Err(format!("v{v} has no lowering")),
        }
        Ok(())
    }

    /// `v`, when it is a value, is the word `w`.
    fn same(&mut self, v: V, w: &str) {
        if self.g.rep(v) != Rep::None {
            let z = self.int(Rep::I64, 0);
            self.define_word(v, &format!("llvm.add {w}, {z} : i64"));
        }
    }

    /// `v` is the `i1` `text` computes.
    fn define_flag(&mut self, v: V, text: &str) {
        if self.g.rep(v) == Rep::Bool {
            return self.define(v, text);
        }
        let c = self.temp(text);
        self.define_word(v, &format!("llvm.zext {c} : i1 to i64"));
    }

    fn tag(&mut self, w: &str) -> String {
        let s = self.int(Rep::I64, u64::from(ValueBits::TAG_SHIFT));
        self.temp(&format!("llvm.lshr {w}, {s} : i64"))
    }

    /// The address in the word `x`, which has the tag `want`.
    fn tagged(&mut self, v: V, x: V, want: u64, fs: Fs) {
        let x = self.word(x);
        let tag = self.tag(&x);
        let other = self.icmp64("ne", &tag, want >> ValueBits::TAG_SHIFT);
        self.exit_if(&other, fs, Reason::Shape);
        let text = self.untag_text(&x);
        self.define_word(v, &text);
    }

    /// What object `p` calls, which has the tag `want`.
    fn callable(&mut self, p: V, want: i32, fs: Fs, reason: Reason) -> Lowering<String> {
        let p = self.word(p);
        let c = self.load(&p, Layout::OBJECT_CALL, "i64")?;
        let c = self.untag(&c);
        let none = self.icmp64("eq", &c, 0);
        self.exit_if(&none, fs, reason);
        let tag = self.load(&c, 0, "i8")?;
        let tag = self.temp(&format!("llvm.zext {tag} : i8 to i32"));
        let other = self.icmp32("ne", &tag, want);
        self.exit_if(&other, fs, reason);
        Ok(c)
    }

    /// The float `f` (its bits in `raw`) as an `i32`; exits when it is none, -0 included.
    fn integral(&mut self, v: V, f: &str, raw: &str, fs: Fs) {
        let i = format!("%v{v}");
        self.define(v, &format!("llvm.fptosi {f} : f64 to i32"));
        let back = self.temp(&format!("llvm.sitofp {i} : i32 to f64"));
        let inexact = self.temp(&format!("llvm.fcmp \"une\" {f}, {back} : f64"));
        self.exit_if(&inexact, fs, Reason::Int);
        let zero = self.icmp32("eq", &i, 0);
        let signed = self.icmp64("ne", raw, 0);
        let minus = self.temp(&format!("llvm.and {zero}, {signed} : i1"));
        self.exit_if(&minus, fs, Reason::Int);
    }

    fn signed(c: Cond) -> &'static str {
        match c {
            Cond::Lt => "slt",
            Cond::Le => "sle",
            Cond::Gt => "sgt",
            Cond::Ge => "sge",
            Cond::Eq => "eq",
            Cond::Ne => "ne",
        }
    }

    fn int_op(&mut self, v: V, op: IntOp, x: V, y: V, fs: Option<Fs>) -> Lowering<()> {
        let (a, b) = (self.i32(x), self.i32(y));
        let r = format!("%v{v}");
        match (op, fs) {
            (IntOp::Add | IntOp::Sub | IntOp::Mul, Some(fs)) => {
                let wa = self.temp(&format!("llvm.sext {a} : i32 to i64"));
                let wb = self.temp(&format!("llvm.sext {b} : i32 to i64"));
                let name = match op {
                    IntOp::Add => "add",
                    IntOp::Sub => "sub",
                    _ => "mul",
                };
                let wide = self.temp(&format!("llvm.{name} {wa}, {wb} : i64"));
                self.define(v, &format!("llvm.trunc {wide} : i64 to i32"));
                let back = self.temp(&format!("llvm.sext {r} : i32 to i64"));
                let over = self.temp(&format!("llvm.icmp \"ne\" {back}, {wide} : i64"));
                self.exit_if(&over, fs, Reason::Int);
                if op == IntOp::Mul {
                    let sign = self.temp(&format!("llvm.or {a}, {b} : i32"));
                    self.minus_zero(&r, &sign, fs);
                }
            }
            (IntOp::Mod, None) => return Err("a modulus without a frame state".into()),
            (IntOp::Mod, Some(fs)) => {
                for k in [0, -1] {
                    let bad = self.icmp32("eq", &b, k);
                    self.exit_if(&bad, fs, Reason::Int);
                }
                self.define(v, &format!("llvm.srem {a}, {b} : i32"));
                self.minus_zero(&r, &a, fs);
            }
            (IntOp::Shl | IntOp::Sar | IntOp::Shr, _) => {
                let mask = self.int(Rep::I32, 31);
                let n = self.temp(&format!("llvm.and {b}, {mask} : i32"));
                let name = match op {
                    IntOp::Shl => "shl",
                    IntOp::Sar => "ashr",
                    _ => "lshr",
                };
                self.define(v, &format!("llvm.{name} {a}, {n} : i32"));
                if let (IntOp::Shr, Some(fs)) = (op, fs) {
                    let large = self.icmp32("slt", &r, 0);
                    self.exit_if(&large, fs, Reason::Int);
                }
            }
            _ => {
                let name = match op {
                    IntOp::Add => "add",
                    IntOp::Sub => "sub",
                    IntOp::Mul => "mul",
                    IntOp::And => "and",
                    IntOp::Or => "or",
                    _ => "xor",
                };
                self.define(v, &format!("llvm.{name} {a}, {b} : i32"));
            }
        }
        Ok(())
    }

    /// Exits when the result `r` is 0 and `sign` negative: JavaScript's is -0.
    fn minus_zero(&mut self, r: &str, sign: &str, fs: Fs) {
        let zero = self.icmp32("eq", r, 0);
        let negative = self.icmp32("slt", sign, 0);
        let both = self.temp(&format!("llvm.and {zero}, {negative} : i1"));
        self.exit_if(&both, fs, Reason::Int);
    }

    // ---- the runtime ----

    fn helper_id(&mut self, h: Helper, n: usize, host: &Host<'_>) -> String {
        let id = host.first + self.gen_.calls.len() as u64;
        self.gen_.calls.push(h);
        self.gen_.arity.push(n);
        self.int(Rep::I64, id)
    }

    /// The text of a call of helper `id` with the words `args`, at most `HELPER_ARGS`: it looks at no more than it has.
    fn helper_text(&mut self, id: String, args: Vec<String>, host: &Host<'_>) -> String {
        let mut words = alloc::vec![Self::CONTEXT.into(), id];
        words.extend(args);
        self.call_text(host.helper, &words)
    }

    fn helper(&mut self, v: V, h: Helper, args: &[V], fs: Option<Fs>, host: &Host<'_>) -> Lowering<()> {
        let id = self.helper_id(h, args.len(), host);
        let mut words: Vec<String> = args.iter().map(|&x| self.word(x)).collect();
        if words.len() > Host::HELPER_ARGS {
            if words.len() > ARGS_WORDS {
                return Err("a helper call with too many operands".into());
            }
            for (i, w) in words.iter().enumerate() {
                self.set_shared(Shared::ARGS + Self::words(i)?, w);
            }
            words = alloc::vec![self.int(Rep::I64, args.len() as u64)];
        }
        let call = self.helper_text(id, words, host);
        self.define_word(v, &call);
        if let Some(fs) = fs
            && h.throws()
        {
            self.pending(fs);
        }
        Ok(())
    }

    /// Stores a word in a heap cell: in place when neither the old one nor the new is a pointer, else through the
    /// collector's barrier.
    fn store_cell(&mut self, base: V, off: i32, w: V, host: &Host<'_>) -> Lowering<()> {
        let (base, w) = (self.word(base), self.word(w));
        let p = self.pointer(&base, off);
        let old = self.temp(&format!("llvm.load {p} : !llvm.ptr -> i64"));
        let any = self.temp(&format!("llvm.or {old}, {w} : i64"));
        let barrier = self.icmp64("uge", &any, j8framework::paragc::WORD_POINTER_MIN);
        let (slow, fast, done) = (self.label(), self.label(), self.label());
        self.stmt(&format!("llvm.cond_br {barrier}, {slow}, {fast}"));
        self.aside(|me| {
            me.start(&slow);
            let id = me.helper_id(Helper::StoreCell, 2, host);
            let k = me.int(Rep::I64, i64::from(off).cast_unsigned());
            let cell = me.temp(&format!("llvm.add {base}, {k} : i64"));
            let call = me.helper_text(id, alloc::vec![cell, w.clone()], host);
            me.temp(&call);
            me.stmt(&format!("llvm.br {done}"));
            Ok(())
        })?;
        self.start(&fast);
        self.stmt(&format!("llvm.store {w}, {p} : i64, !llvm.ptr"));
        self.stmt(&format!("llvm.br {done}"));
        self.start(&done);
        Ok(())
    }

    /// Asks the runtime for an interrupt, a collection or a pause when the budget is spent.
    fn poll(&mut self, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let left = self.shared(Shared::BUDGET);
        let spent = self.icmp64("sle", &left, 0);
        self.slow(&spent, fs, Reason::Poll, |me| me.call_text(host.poll, &[Self::CONTEXT.into()]))
    }

    /// The frame against the end of the stack. The outermost frame always takes the slow way, where the runtime notes
    /// it (`Host::enter`).
    fn enter(&mut self, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        if !host.native() {
            return Err("a stack check outside a native entry".into());
        }
        let floor = self.shared(Shared::STACK_FLOOR);
        let deep = self.temp(&format!("llvm.icmp \"ult\" %frame, {floor} : i64"));
        self.slow(&deep, fs, Reason::Depth, |me| me.call_text(host.enter, &[Self::CONTEXT.into(), "%frame".into()]))
    }

    /// When `c` is set, asks the runtime, and exits unless it answers 0.
    fn slow(&mut self, c: &str, fs: Fs, reason: Reason, ask: impl FnOnce(&mut Self) -> String) -> Lowering<()> {
        let (slow, done) = (self.label(), self.label());
        self.stmt(&format!("llvm.cond_br {c}, {slow}, {done}"));
        self.aside(|me| {
            me.start(&slow);
            let call = ask(me);
            let r = me.temp(&call);
            let stop = me.icmp64("ne", &r, 0);
            me.exit_if(&stop, fs, reason);
            me.stmt(&format!("llvm.br {done}"));
            Ok(())
        })?;
        self.start(&done);
        Ok(())
    }

    /// A global through its cache: a value and the epoch it was read in.
    fn global(&mut self, v: V, k: u32, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let cache = *host.globals.get(k as usize).ok_or("a global without a cache")?;
        let cache = self.int(Rep::I64, cache);
        let epoch = self.shared(Shared::EPOCH);
        let seen = self.load(&cache, 0, "i64")?;
        let hit = self.temp(&format!("llvm.icmp \"eq\" {epoch}, {seen} : i64"));
        let (fast, slow, done) = (self.label(), self.label(), self.label());
        self.stmt(&format!("llvm.cond_br {hit}, {fast}, {slow}"));
        self.aside(|me| {
            me.start(&slow);
            let id = me.helper_id(Helper::GlobalProbe(k), 1, host);
            let call = me.helper_text(id, alloc::vec![cache.clone()], host);
            let w = me.temp(&call);
            let miss = me.shared(Shared::MISS);
            let missed = me.icmp64("ne", &miss, 0);
            me.exit_if(&missed, fs, Reason::Func);
            me.pending(fs);
            me.stmt(&format!("llvm.br {done}({w} : i64)"));
            Ok(())
        })?;
        self.start(&fast);
        let w = self.load(&cache, 8, "i64")?;
        self.stmt(&format!("llvm.br {done}({w} : i64)"));
        self.temps += 1;
        let w = format!("%t{}", self.temps);
        let _ = writeln!(self.out, "  {done}({w}: i64):");
        self.same(v, &w);
        Ok(())
    }

    /// The branch on `c` from block `b`.
    pub(super) fn branch(&mut self, b: B, c: V, yes: B, no: B) -> Lowering<()> {
        let c = self.flag(c);
        let (yes, no) = (self.edge(b, yes)?, self.edge(b, no)?);
        self.stmt(&format!("llvm.cond_br {c}, {yes}, {no}"));
        Ok(())
    }
}
