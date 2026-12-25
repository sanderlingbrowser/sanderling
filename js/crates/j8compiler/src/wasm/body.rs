//! One WebAssembly function body: the validator's operand stack becomes registers (see `emit`).
//!
//! Operands map to fields in stack order: `a`, `b` take the popped values and `d` the result. An instruction that
//! also reads its `d` takes the first popped value there (`replace_lane`, `table.grow`: the result stays in that
//! slot) or the last one (stores, `select`-like three-operand instructions, lane loads: the result, if any, is
//! moved down to the first popped slot). A range instruction (calls, `throw`, `struct.new`, bulk memory and
//! table operations) reads its values from `base` laid out by their widths, and writes its results there.

use alloc::format;
use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, Fmt, Op, WasmCatch, WasmCatchKind, WasmFunction, WasmHandler, WasmMemArg, WasmRefType};
use wasmparser::{BlockType, Catch, CompositeInnerType, FuncValidator, FunctionBody, Operator, RefType, ValType, ValidatorResources, WasmModuleResources};

use super::emit::{Emitter, Label};
use super::{Convert, Leb, WasmError, WasmErrorKind};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Block,
    Loop,
    If,
    Else,
}

struct Control {
    frame: Frame,
    /// The operand slot of the block's first parameter / result.
    base: u32,
    params: u32,
    results: u32,
    /// A loop's first instruction; the first instruction a `try_table` covers.
    start: u32,
    exit: Label,
    otherwise: Option<Label>,
    catches: Option<Vec<WasmCatch>>,
}

impl Control {
    fn arity(&self) -> u32 {
        if self.frame == Frame::Loop { self.params } else { self.results }
    }
}

/// Where an instruction that reads its `d` takes it from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// `d` is only written.
    No,
    /// The first popped value; the result stays in its slot.
    First,
    /// The last popped value; a result is moved down to the first popped slot.
    Last,
}

pub(super) struct Body<'a, 'm> {
    pub(super) module: &'m [u8],
    pub(super) v: FuncValidator<ValidatorResources>,
    pub(super) func: FunctionBody<'a>,
    e: Emitter,
    /// The register of each local.
    locals: Vec<u32>,
    /// The register of each operand slot before the current operator, and one past the top.
    at: Vec<u32>,
    /// The same after it.
    post: Vec<u32>,
    /// Slots whose value is still in a local's register (`local.get` emits nothing).
    alias: Vec<Option<u32>>,
    controls: Vec<Control>,
    results: u32,
}

impl<'a, 'm> Body<'a, 'm> {
    pub(super) fn new(module: &'m [u8], v: FuncValidator<ValidatorResources>, func: FunctionBody<'a>) -> Self {
        Self { module, v, func, e: Emitter::new(0, false), locals: Vec::new(), at: Vec::new(), post: Vec::new(), alias: Vec::new(), controls: Vec::new(), results: 0 }
    }

    fn width(t: Option<ValType>) -> u32 {
        if t == Some(ValType::V128) { 2 } else { 1 }
    }

    fn words<'t>(types: impl IntoIterator<Item = &'t ValType>) -> u32 {
        types.into_iter().map(|&t| Self::width(Some(t))).sum()
    }

    /// The function, or `Err(e)` with `Body::too_long(&e)` when its branches need long mode.
    pub(super) fn compile(mut self, ty: u32, params: u32, results: u32, long: bool) -> Result<WasmFunction, WasmError> {
        let mut reader = self.func.get_locals_reader()?;
        for _ in 0..reader.get_count() {
            let at = reader.original_position();
            let (n, t) = reader.read()?;
            self.v.define_locals(at, n, t)?;
        }
        self.compile_body(ty, params, results, long)
    }

    pub(super) fn too_long(e: &WasmError) -> bool {
        e.kind == WasmErrorKind::Unsupported && &*e.message == LONG
    }

    fn compile_body(&mut self, ty: u32, params: u32, results: u32, long: bool) -> Result<WasmFunction, WasmError> {
        let total = self.v.len_locals();
        self.locals.clear();
        let mut next = 0u32;
        for i in 0..total {
            self.locals.push(next);
            next += Self::width(self.v.get_local_type(i));
        }
        let param_words = self.locals.get(params as usize).copied().unwrap_or(next);
        self.e = Emitter::new(next, long);
        self.at.clear();
        self.at.push(next);
        self.alias.clear();
        self.controls.clear();
        self.results = results;
        let result_words = self.v.resources().sub_type_at(ty).map_or(results, |t| Self::words(t.unwrap_func().results()));
        self.e.touch(next + result_words.max(1));
        self.controls.push(Control { frame: Frame::Block, base: 0, params: 0, results, start: 0, exit: Label::default(), otherwise: None, catches: None });
        let mut ops = self.func.get_operators_reader()?;
        while !ops.eof() {
            let (op, pos) = ops.read_with_offset()?;
            let at = usize::try_from(pos).unwrap_or(usize::MAX);
            let h = self.height();
            let live = self.reachable();
            let lo = self.frame_height();
            self.v.op(pos, &op)?;
            self.relayout(lo.min(self.frame_height()));
            self.operator(&op, at, h, live, result_words)?;
            core::mem::swap(&mut self.at, &mut self.post);
        }
        if self.v.control_stack_height() != 0 {
            return Err(WasmError { kind: WasmErrorKind::Invalid, message: "function body does not end".into(), offset: usize::try_from(ops.original_position()).unwrap_or(usize::MAX) });
        }
        let mut e = core::mem::replace(&mut self.e, Emitter::new(0, false));
        if e.overflow {
            return Err(WasmError::unsupported(0, LONG));
        }
        let handlers = core::mem::take(&mut e.handlers);
        let code = e.finish(u16::try_from(param_words).unwrap_or(u16::MAX))?;
        Ok(WasmFunction { ty, params, results, code, handlers: handlers.into() })
    }

    fn height(&self) -> u32 {
        self.v.operand_stack_height()
    }

    fn frame_height(&self) -> u32 {
        self.v.get_control_frame(0).map_or(0, |f| u32::try_from(f.height).unwrap_or(0))
    }

    fn reachable(&self) -> bool {
        self.v.get_control_frame(0).is_some_and(|f| !f.unreachable)
    }

    /// `post` from `at`: the slots below `lo` keep their registers, the ones above are laid out by their types.
    fn relayout(&mut self, lo: u32) {
        let h2 = self.v.operand_stack_height() as usize;
        let lo = (lo as usize).min(self.at.len() - 1);
        self.post.clear();
        self.post.extend_from_slice(&self.at[..=lo]);
        for s in lo..h2 {
            let t = self.v.get_operand_type(h2 - 1 - s).flatten();
            let r = self.post[s] + Self::width(t);
            self.post.push(r);
        }
        let top = self.post[h2];
        self.e.touch(top);
    }

    // ---- registers ----

    /// The register of slot `s` before the operator: where its value is read from.
    fn src(&self, s: u32) -> u32 {
        match self.alias.get(s as usize).copied().flatten() {
            Some(local) => self.locals[local as usize],
            None => self.at[s as usize],
        }
    }

    /// The register of slot `s` after the operator, which writes it.
    fn dst(&mut self, s: u32) -> u32 {
        if let Some(a) = self.alias.get_mut(s as usize) {
            *a = None;
        }
        self.post[s as usize]
    }

    fn width_post(&self, s: u32) -> u32 {
        self.post[s as usize + 1] - self.post[s as usize]
    }

    fn local_width(&self, local: u32) -> u32 {
        Self::width(self.v.get_local_type(local))
    }

    /// Slot `s`'s own register, holding its value: an instruction writes it in place.
    fn own(&mut self, s: u32) -> u32 {
        if let Some(local) = self.alias.get(s as usize).copied().flatten() {
            let (r, w) = (self.at[s as usize], self.local_width(local));
            self.e.mov(r, self.locals[local as usize], w);
            self.alias[s as usize] = None;
        }
        self.at[s as usize]
    }

    fn alias(&mut self, s: u32, local: u32) {
        let i = s as usize;
        if self.alias.len() <= i {
            self.alias.resize(i + 1, None);
        }
        self.alias[i] = Some(local);
    }

    /// Copies the slots below `below` that read `local` into their own registers: `local` is about to change.
    fn spill(&mut self, local: u32, below: u32) {
        for s in 0..below.min(u32::try_from(self.alias.len()).unwrap_or(0)) {
            if self.alias[s as usize] == Some(local) {
                self.own(s);
            }
        }
    }

    /// Every slot below `below` in its own register: before control flow and range instructions.
    fn materialize(&mut self, below: u32) {
        for s in 0..below.min(u32::try_from(self.alias.len()).unwrap_or(0)) {
            self.own(s);
        }
        self.forget();
    }

    fn forget(&mut self) {
        self.alias.clear();
        self.e.join();
    }

    fn set_local(&mut self, local: u32, top: u32, tee: bool) {
        let (l, w) = (self.locals[local as usize], self.local_width(local));
        if let Some(m) = self.alias.get(top as usize).copied().flatten() {
            self.spill(local, top);
            if m != local {
                self.e.mov(l, self.locals[m as usize], w);
            }
        } else {
            let t = self.at[top as usize];
            match self.e.take_definition(t) {
                Some(def) => {
                    self.spill(local, top);
                    self.e.redefine(def, l);
                }
                None => {
                    self.spill(local, top);
                    self.e.mov(l, t, w);
                }
            }
        }
        if tee {
            self.alias(top, local);
        } else if let Some(a) = self.alias.get_mut(top as usize) {
            *a = None;
        }
    }

    // ---- branches ----

    fn control(&self, depth: u32) -> usize {
        self.controls.len() - 1 - depth as usize
    }

    /// Moves `words` registers from `from` to the block's base and jumps there.
    fn branch_from(&mut self, depth: u32, from: u32, words: u32) {
        let i = self.control(depth);
        let to = self.at[self.controls[i].base as usize];
        self.e.mov(to, from, words);
        if self.controls[i].frame == Frame::Loop {
            let start = self.controls[i].start;
            self.e.branch_back(Op::Jump, 0, 0, start);
        } else {
            self.e.jump(&mut self.controls[i].exit);
        }
    }

    /// Branches to the block `depth` out with the values on top of a stack `height` slots high.
    fn branch(&mut self, depth: u32, height: u32) {
        let n = self.controls[self.control(depth)].arity();
        let (from, top) = (self.at[(height - n) as usize], self.at[height as usize]);
        self.branch_from(depth, from, top - from);
    }

    fn needs_moves(&self, depth: u32, height: u32) -> bool {
        let c = &self.controls[self.control(depth)];
        c.arity() > 0 && height - c.arity() != c.base
    }

    fn conditional(&mut self, on: Op, off: Op, a: u32, b: u32, depth: u32, height: u32) {
        let i = self.control(depth);
        if !self.needs_moves(depth, height) {
            if self.controls[i].frame == Frame::Loop {
                let start = self.controls[i].start;
                self.e.branch_back(on, a, b, start);
            } else {
                self.e.branch(on, a, b, &mut self.controls[i].exit);
            }
            return;
        }
        let mut skip = Label::default();
        self.e.branch(off, a, b, &mut skip);
        self.branch(depth, height);
        self.e.bind(&mut skip);
    }

    // ---- types ----

    fn arity(&self, bt: BlockType) -> (u32, u32) {
        match bt {
            BlockType::Empty => (0, 0),
            BlockType::Type(_) => (0, 1),
            BlockType::FuncType(i) => self.signature(i),
        }
    }

    fn signature(&self, type_index: u32) -> (u32, u32) {
        self.v.resources().sub_type_at(type_index).map_or((0, 0), |t| {
            let f = t.unwrap_func();
            (u32::try_from(f.params().len()).unwrap_or(0), u32::try_from(f.results().len()).unwrap_or(0))
        })
    }

    fn fields(&self, type_index: u32) -> u32 {
        self.v.resources().sub_type_at(type_index).map_or(0, |t| match &t.composite_type.inner {
            CompositeInnerType::Struct(st) => u32::try_from(st.fields.len()).unwrap_or(0),
            _ => 0,
        })
    }

    fn tag_words(&self, tag: u32) -> (u32, u32) {
        self.v.resources().tag_at(tag).map_or((0, 0), |t| (u32::try_from(t.params().len()).unwrap_or(0), Self::words(t.params())))
    }

    fn ref_type(nullable: bool, hty: wasmparser::HeapType) -> WasmRefType {
        RefType::new(nullable, hty).map_or(WasmRefType { nullable, heap: j8bytecode::WasmHeapType::None }, Convert::convert)
    }

    fn index(at: usize, v: u32, what: &str) -> Result<u32, WasmError> {
        if u16::try_from(v).is_ok() { Ok(v) } else { Err(WasmError::unsupported(at, format!("{what} {v} does not fit 16 bits"))) }
    }

    // ---- operators ----

    /// Operators that branch, join or read a range of registers: every slot is in its own register first.
    fn shaped(op: &Operator<'_>) -> bool {
        matches!(
            op,
            Operator::Block { .. }
                | Operator::Loop { .. }
                | Operator::If { .. }
                | Operator::TryTable { .. }
                | Operator::Else
                | Operator::End
                | Operator::Unreachable
                | Operator::Br { .. }
                | Operator::BrIf { .. }
                | Operator::BrOnNull { .. }
                | Operator::BrOnNonNull { .. }
                | Operator::BrTable { .. }
                | Operator::BrOnCast { .. }
                | Operator::BrOnCastFail { .. }
                | Operator::Return
                | Operator::Call { .. }
                | Operator::ReturnCall { .. }
                | Operator::CallIndirect { .. }
                | Operator::ReturnCallIndirect { .. }
                | Operator::CallRef { .. }
                | Operator::ReturnCallRef { .. }
                | Operator::MemoryInit { .. }
                | Operator::MemoryCopy { .. }
                | Operator::MemoryFill { .. }
                | Operator::TableInit { .. }
                | Operator::TableCopy { .. }
                | Operator::TableFill { .. }
                | Operator::ArrayFill { .. }
                | Operator::ArrayCopy { .. }
                | Operator::ArrayInitData { .. }
                | Operator::ArrayInitElem { .. }
                | Operator::ArrayNew { .. }
                | Operator::ArrayNewFixed { .. }
                | Operator::ArrayNewData { .. }
                | Operator::ArrayNewElem { .. }
                | Operator::StructNew { .. }
                | Operator::Throw { .. }
                | Operator::ThrowRef
        )
    }

    #[expect(clippy::too_many_lines, reason = "one arm per WebAssembly control and special-shape operator")]
    fn operator(&mut self, op: &Operator<'_>, at: usize, h: u32, live: bool, result_words: u32) -> Result<(), WasmError> {
        if !live {
            self.forget();
        } else if Self::shaped(op) {
            self.materialize(h);
        }
        match *op {
            Operator::Block { blockty } | Operator::Loop { blockty } | Operator::If { blockty } => {
                let (p, r) = self.arity(blockty);
                let is_if = matches!(op, Operator::If { .. });
                let top = if is_if { h.saturating_sub(1) } else { h };
                let otherwise = if is_if && live {
                    let mut l = Label::default();
                    let c = self.at[(h - 1) as usize];
                    self.e.branch(Op::JumpIfZero, c, 0, &mut l);
                    Some(l)
                } else {
                    None
                };
                let frame = match op {
                    Operator::Loop { .. } => Frame::Loop,
                    Operator::If { .. } => Frame::If,
                    _ => Frame::Block,
                };
                self.e.join();
                let start = self.e.pc();
                self.controls.push(Control { frame, base: top.saturating_sub(p), params: p, results: r, start, exit: Label::default(), otherwise, catches: None });
            }
            Operator::TryTable { ref try_table } => {
                let (p, r) = self.arity(try_table.ty);
                // Code that never runs may have fewer values than the block takes.
                let land = h.saturating_sub(p);
                let mut catches = Vec::new();
                if live {
                    let mut over = Label::default();
                    self.e.jump(&mut over);
                    for c in &try_table.catches {
                        let (kind, tag, label) = match *c {
                            Catch::One { tag, label } => (WasmCatchKind::Catch, tag, label),
                            Catch::OneRef { tag, label } => (WasmCatchKind::CatchRef, tag, label),
                            Catch::All { label } => (WasmCatchKind::CatchAll, 0, label),
                            Catch::AllRef { label } => (WasmCatchKind::CatchAllRef, 0, label),
                        };
                        let payload = match kind {
                            WasmCatchKind::Catch | WasmCatchKind::CatchRef => self.tag_words(tag).1,
                            _ => 0,
                        };
                        let words = payload + u32::from(matches!(kind, WasmCatchKind::CatchRef | WasmCatchKind::CatchAllRef));
                        let target = self.e.pc();
                        let reg = self.at[land as usize];
                        self.e.touch(reg + words);
                        self.e.join();
                        self.branch_from(label, reg, words);
                        catches.push(WasmCatch { kind, tag, target, land: reg });
                    }
                    self.e.bind(&mut over);
                }
                let start = self.e.pc();
                self.controls.push(Control { frame: Frame::Block, base: land, params: p, results: r, start, exit: Label::default(), otherwise: None, catches: live.then_some(catches) });
            }
            Operator::Else => {
                let i = self.controls.len() - 1;
                if live {
                    self.e.jump(&mut self.controls[i].exit);
                }
                if let Some(mut o) = self.controls[i].otherwise.take() {
                    self.e.bind(&mut o);
                }
                self.e.join();
                self.controls[i].frame = Frame::Else;
            }
            Operator::End => {
                let mut c = self.controls.pop().ok_or_else(|| WasmError::unsupported(at, "end"))?;
                let here = self.e.pc();
                if let Some(catches) = c.catches.take() {
                    self.e.handlers.push(WasmHandler { start: c.start, end: here, catches: catches.into() });
                }
                self.e.bind(&mut c.exit);
                if let Some(mut o) = c.otherwise.take() {
                    self.e.bind(&mut o);
                }
                self.e.join();
                if self.controls.is_empty() {
                    let base = self.at[0];
                    self.e.op(Op::ReturnN, 0, base, result_words);
                }
            }
            _ if !live => {}
            Operator::Nop | Operator::Drop => {}
            Operator::Unreachable => {
                self.e.op(Op::Unreachable, 0, 0, 0);
            }
            Operator::Br { relative_depth } => self.branch(relative_depth, h),
            Operator::BrIf { relative_depth } => {
                let c = self.at[(h - 1) as usize];
                self.conditional(Op::JumpIfNonZero, Op::JumpIfZero, c, 0, relative_depth, h - 1);
            }
            Operator::BrOnNull { relative_depth } => {
                let r = self.at[(h - 1) as usize];
                self.conditional(Op::BrOnNull, Op::BrOnNonNull, r, 0, relative_depth, h - 1);
            }
            Operator::BrOnNonNull { relative_depth } => {
                let r = self.at[(h - 1) as usize];
                self.conditional(Op::BrOnNonNull, Op::BrOnNull, r, 0, relative_depth, h);
            }
            Operator::BrOnCast { relative_depth, from_ref_type, to_ref_type } | Operator::BrOnCastFail { relative_depth, from_ref_type, to_ref_type } => {
                let r = self.at[(h - 1) as usize];
                let k = self.e.constant(Constant::Cast { from: from_ref_type.convert(), to: to_ref_type.convert() });
                let (on, off) = if matches!(op, Operator::BrOnCast { .. }) { (Op::BrOnCast, Op::BrOnCastFail) } else { (Op::BrOnCastFail, Op::BrOnCast) };
                self.conditional(on, off, r, k, relative_depth, h);
            }
            Operator::BrTable { ref targets } => {
                let index = self.at[(h - 1) as usize];
                let depths: Vec<u32> = targets.targets().collect::<Result<_, _>>()?;
                let table = self.e.jump_table(index, depths.len());
                let mut stubs: Vec<(u32, u32)> = alloc::vec![(targets.default(), self.e.pc())];
                self.branch(targets.default(), h - 1);
                for (case, d) in depths.into_iter().enumerate() {
                    let stub = match stubs.iter().find(|(x, _)| *x == d) {
                        Some(&(_, s)) => s,
                        None => {
                            let s = self.e.pc();
                            self.branch(d, h - 1);
                            stubs.push((d, s));
                            s
                        }
                    };
                    self.e.bind_case(table, case, stub);
                }
            }
            Operator::Return => {
                let n = self.results;
                let (from, top) = (self.at[(h - n) as usize], self.at[h as usize]);
                self.e.op(Op::ReturnN, 0, from, top - from);
            }
            Operator::LocalGet { local_index } => {
                self.dst(h);
                self.alias(h, local_index);
            }
            Operator::LocalSet { local_index } => self.set_local(local_index, h - 1, false),
            Operator::LocalTee { local_index } => self.set_local(local_index, h - 1, true),
            Operator::Select | Operator::TypedSelect { .. } | Operator::TypedSelectMulti { .. } => {
                let (x, y, c) = (self.src(h - 3), self.src(h - 2), self.src(h - 1));
                let w = self.width_post(h - 3);
                let s = self.at[h as usize];
                self.e.touch(s + w);
                for i in 0..w {
                    self.e.mov(s + i, c, 1);
                }
                for i in 0..w {
                    self.e.op(Op::Select, s + i, x + i, y + i);
                }
                let d = self.dst(h - 3);
                self.e.mov(d, s, w);
            }
            Operator::I32Const { value } => {
                let d = self.dst(h);
                self.e.define_wide(Op::LoadInt32, d, value.cast_unsigned());
            }
            Operator::I64Const { value } => {
                let d = self.dst(h);
                if let Ok(v) = i32::try_from(value) {
                    self.e.define_wide(Op::LoadInt64, d, v.cast_unsigned());
                } else {
                    let k = self.e.constant(Constant::Bits(value.cast_unsigned()));
                    self.e.define_wide(Op::LoadBits, d, k);
                }
            }
            Operator::F32Const { value } => {
                let d = self.dst(h);
                self.e.define_wide(Op::LoadInt32, d, value.bits());
            }
            Operator::F64Const { value } => {
                let d = self.dst(h);
                let k = self.e.constant(Constant::Bits(value.bits()));
                self.e.define_wide(Op::LoadBits, d, k);
            }
            Operator::V128Const { value } => {
                let d = self.dst(h);
                let k = self.e.constant(Constant::V128(value.i128().to_le_bytes()));
                self.e.define_wide(Op::S128Const, d, k);
            }
            Operator::GlobalGet { global_index } => {
                let d = self.dst(h);
                self.e.define_wide(Op::GlobalGet, d, global_index);
            }
            Operator::GlobalSet { global_index } => {
                let s = self.src(h - 1);
                self.e.wide(Op::GlobalSet, s, global_index);
            }
            Operator::RefNull { hty } => {
                let d = self.dst(h);
                let k = self.e.constant(Constant::RefType(Self::ref_type(true, hty)));
                self.e.define_wide(Op::RefNull, d, k);
            }
            Operator::RefFunc { function_index } => {
                let d = self.dst(h);
                self.e.define_wide(Op::RefFunc, d, function_index);
            }
            Operator::RefTestNonNull { hty } | Operator::RefTestNullable { hty } | Operator::RefCastNonNull { hty } | Operator::RefCastNullable { hty } => {
                let (o, nullable) = match op {
                    Operator::RefTestNonNull { .. } => (Op::RefTest, false),
                    Operator::RefTestNullable { .. } => (Op::RefTestNull, true),
                    Operator::RefCastNonNull { .. } => (Op::RefCast, false),
                    _ => (Op::RefCastNull, true),
                };
                let k = self.e.constant(Constant::RefType(Self::ref_type(nullable, hty)));
                let a = self.src(h - 1);
                let d = self.dst(h - 1);
                self.e.define(o, d, a, k);
            }
            Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
                let ti = self.v.resources().type_index_of_function(function_index).unwrap_or(0);
                let (p, r) = self.signature(ti);
                let f = Self::index(at, function_index, "function")?;
                let (base, top) = (self.at[(h - p) as usize], self.at[h as usize]);
                if r > 0 && matches!(op, Operator::Call { .. }) {
                    self.e.touch(self.post[(h - p + r) as usize]);
                }
                let o = if matches!(op, Operator::Call { .. }) { Op::CallFunction } else { Op::ReturnCall };
                self.e.op(o, f, top - base, base);
            }
            Operator::CallIndirect { type_index, table_index } | Operator::ReturnCallIndirect { type_index, table_index } => {
                let (p, _) = self.signature(type_index);
                let (base, index) = (self.at[(h - 1 - p) as usize], self.at[(h - 1) as usize]);
                let k = self.e.constant(Constant::Indirect { table: table_index, ty: type_index });
                let o = if matches!(op, Operator::CallIndirect { .. }) { Op::CallIndirect } else { Op::ReturnCallIndirect };
                self.e.op(o, k, index - base, base);
            }
            Operator::CallRef { type_index } | Operator::ReturnCallRef { type_index } => {
                let (p, _) = self.signature(type_index);
                let (base, callee) = (self.at[(h - 1 - p) as usize], self.at[(h - 1) as usize]);
                let o = if matches!(op, Operator::CallRef { .. }) { Op::CallRef } else { Op::ReturnCallRef };
                self.e.op(o, 0, callee - base, base);
            }
            Operator::MemoryInit { data_index, mem } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::MemoryInit, Self::index(at, mem, "memory")?, Self::index(at, data_index, "data segment")?, base);
            }
            Operator::MemoryCopy { dst_mem, src_mem } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::MemoryCopy, Self::index(at, dst_mem, "memory")?, Self::index(at, src_mem, "memory")?, base);
            }
            Operator::MemoryFill { mem } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::MemoryFill, Self::index(at, mem, "memory")?, 0, base);
            }
            Operator::MemorySize { mem } => {
                let d = self.dst(h);
                self.e.define_wide(Op::MemorySize, d, mem);
            }
            Operator::MemoryGrow { mem } => {
                let a = self.src(h - 1);
                let d = self.dst(h - 1);
                self.e.define(Op::MemoryGrow, d, a, Self::index(at, mem, "memory")?);
            }
            Operator::DataDrop { data_index } => {
                self.e.wide(Op::DataDrop, 0, data_index);
            }
            Operator::ElemDrop { elem_index } => {
                self.e.wide(Op::ElemDrop, 0, elem_index);
            }
            Operator::TableInit { elem_index, table } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::TableInit, Self::index(at, table, "table")?, Self::index(at, elem_index, "element segment")?, base);
            }
            Operator::TableCopy { dst_table, src_table } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::TableCopy, Self::index(at, dst_table, "table")?, Self::index(at, src_table, "table")?, base);
            }
            Operator::TableFill { table } => {
                let base = self.at[(h - 3) as usize];
                self.e.op(Op::TableFill, Self::index(at, table, "table")?, 0, base);
            }
            Operator::TableGet { table } => {
                let a = self.src(h - 1);
                let d = self.dst(h - 1);
                self.e.define(Op::TableGet, d, a, Self::index(at, table, "table")?);
            }
            Operator::TableSet { table } => {
                let (i, v) = (self.src(h - 2), self.src(h - 1));
                self.e.op(Op::TableSet, v, i, Self::index(at, table, "table")?);
            }
            Operator::TableSize { table } => {
                let d = self.dst(h);
                self.e.define_wide(Op::TableSize, d, table);
            }
            Operator::TableGrow { table } => {
                let n = self.src(h - 1);
                let d = self.own(h - 2);
                self.e.op(Op::TableGrow, d, n, Self::index(at, table, "table")?);
                self.dst(h - 2);
            }
            Operator::StructNew { struct_type_index } => {
                let n = self.fields(struct_type_index);
                let base = self.at[(h - n) as usize];
                let k = self.e.constant(Constant::Type(struct_type_index));
                self.e.op(Op::StructNew, k, n, base);
            }
            Operator::StructNewDefault { struct_type_index } => {
                let d = self.dst(h);
                let k = self.e.constant(Constant::Type(struct_type_index));
                self.e.define_wide(Op::StructNewDefault, d, k);
            }
            Operator::StructGet { field_index, .. } | Operator::StructGetS { field_index, .. } | Operator::StructGetU { field_index, .. } => {
                let o = match op {
                    Operator::StructGet { .. } => Op::StructGet,
                    Operator::StructGetS { .. } => Op::StructGetS,
                    _ => Op::StructGetU,
                };
                let a = self.src(h - 1);
                let d = self.dst(h - 1);
                self.e.define(o, d, a, Self::index(at, field_index, "field")?);
            }
            Operator::StructSet { field_index, .. } => {
                let (r, v) = (self.src(h - 2), self.src(h - 1));
                self.e.op(Op::StructSet, v, r, Self::index(at, field_index, "field")?);
            }
            Operator::ArrayNew { array_type_index } => {
                let base = self.at[(h - 2) as usize];
                let k = self.e.constant(Constant::Type(array_type_index));
                self.e.op(Op::ArrayNew, k, 0, base);
            }
            Operator::ArrayNewDefault { array_type_index } => {
                let a = self.src(h - 1);
                let d = self.dst(h - 1);
                let k = self.e.constant(Constant::Type(array_type_index));
                self.e.define(Op::ArrayNewDefault, d, a, k);
            }
            Operator::ArrayNewFixed { array_type_index, array_size } => {
                let base = self.at[(h - array_size) as usize];
                let k = self.e.constant(Constant::Type(array_type_index));
                self.e.touch(base + 1);
                self.e.op(Op::ArrayNewFixed, k, Self::index(at, array_size, "array size")?, base);
            }
            Operator::ArrayNewData { array_type_index, array_data_index: s } | Operator::ArrayNewElem { array_type_index, array_elem_index: s } => {
                let base = self.at[(h - 2) as usize];
                let k = self.e.constant(Constant::Type(array_type_index));
                let o = if matches!(op, Operator::ArrayNewData { .. }) { Op::ArrayNewData } else { Op::ArrayNewElem };
                self.e.op(o, k, Self::index(at, s, "segment")?, base);
            }
            Operator::ArrayFill { .. } => {
                let base = self.at[(h - 4) as usize];
                self.e.op(Op::ArrayFill, 0, 0, base);
            }
            Operator::ArrayCopy { .. } => {
                let base = self.at[(h - 5) as usize];
                self.e.op(Op::ArrayCopy, 0, 0, base);
            }
            Operator::ArrayInitData { array_data_index: s, .. } | Operator::ArrayInitElem { array_elem_index: s, .. } => {
                let base = self.at[(h - 4) as usize];
                let o = if matches!(op, Operator::ArrayInitData { .. }) { Op::ArrayInitData } else { Op::ArrayInitElem };
                self.e.op(o, Self::index(at, s, "segment")?, 0, base);
            }
            Operator::Throw { tag_index } => {
                let (n, _) = self.tag_words(tag_index);
                let (base, top) = (self.at[(h - n) as usize], self.at[h as usize]);
                self.e.op(Op::ThrowTag, Self::index(at, tag_index, "tag")?, top - base, base);
            }
            Operator::ThrowRef => {
                let r = self.at[(h - 1) as usize];
                self.e.op(Op::ThrowRef, 0, r, 0);
            }
            Operator::I8x16Shuffle { lanes } => {
                let x = self.src(h - 2);
                let y = self.own(h - 1);
                let k = self.e.constant(Constant::V128(lanes));
                self.e.op(Op::I8x16Shuffle, y, x, k);
                let d = self.dst(h - 2);
                self.e.mov(d, y, 2);
            }
            _ => self.generic(op, at, h)?,
        }
        Ok(())
    }

    /// An operator that is one instruction of the shape its `#[op]` declares.
    fn generic(&mut self, op: &Operator<'_>, at: usize, h: u32) -> Result<(), WasmError> {
        let (code, mut imm) = self.raw(at);
        let mut o = Op::from_wasm(code).ok_or_else(|| WasmError::unsupported(at, format!("{op:?}")))?;
        let reads = Self::reads(o);
        let m = u32::from(!Self::stores(o));
        let n = h + m - self.height();
        // The `b` / `imm` field: a memory argument or a lane.
        let mut third = 0u32;
        if let Some(lane) = Self::memory_access(o) {
            let (align, k) = Leb::u64(&self.module[imm..]);
            imm += k;
            let memory = if align & 0x40 != 0 {
                let (v, k) = Leb::u64(&self.module[imm..]);
                imm += k;
                u32::try_from(v).unwrap_or(u32::MAX)
            } else {
                0
            };
            let (offset, k) = Leb::u64(&self.module[imm..]);
            imm += k;
            if lane || memory != 0 || offset > u64::from(u16::MAX) {
                let lane = if lane { self.module[imm] } else { 0 };
                third = self.e.constant(Constant::MemArg(WasmMemArg { op: o, memory, offset, lane }));
                if !lane_access(o) {
                    o = if m == 0 { Op::MemStore } else { Op::MemLoad };
                }
            } else {
                third = u32::try_from(offset).unwrap_or(0);
            }
        } else if Self::lane(o) {
            third = u32::from(self.module[imm]);
        }
        let spec = o.spec();
        let args = spec.args();
        let regs: Vec<usize> = (0..3).filter(|&i| args[i] == Arg::Reg).collect();
        let mut fields = [0u32; 3];
        if let Some(i) = (0..3).find(|&i| matches!(args[i], Arg::Count | Arg::Pool | Arg::Imm)) {
            fields[i] = third;
        }
        let inputs: Vec<usize> = regs.iter().copied().filter(|&i| i != 0 || reads != Reads::No).collect();
        let shape = || WasmError::unsupported(at, format!("{op:?}: shape"));
        if u32::try_from(inputs.len()).ok() != Some(n) || (m == 1 && regs.first() != Some(&0)) {
            return Err(shape());
        }
        // The slot `d` is read from, and the other inputs in stack order.
        let (d_slot, others): (Option<u32>, Vec<u32>) = match reads {
            Reads::No => (None, (h - n..h).collect()),
            Reads::First => (Some(h - n), (h - n + 1..h).collect()),
            Reads::Last => (Some(h - 1), (h - n..h - 1).collect()),
        };
        for (&i, s) in inputs.iter().filter(|&&i| i != 0).zip(others) {
            fields[i] = self.src(s);
        }
        match d_slot {
            None => {
                let d = self.dst(h - n);
                fields[0] = d;
                if spec.fmt() == Fmt::U {
                    self.e.define_wide(o, d, fields[1]);
                } else {
                    self.e.define(o, d, fields[1], fields[2]);
                }
            }
            Some(s) if m == 0 => {
                fields[0] = self.src(s);
                self.e.op(o, fields[0], fields[1], fields[2]);
            }
            Some(s) => {
                let r = self.own(s);
                self.e.op(o, r, fields[1], fields[2]);
                let w = self.width_post(h - n);
                let d = self.dst(h - n);
                self.e.mov(d, r, w);
            }
        }
        Ok(())
    }

    /// Instructions that read their `d`.
    fn reads(op: Op) -> Reads {
        use Op as O;
        match op {
            O::I8x16ReplaceLane | O::I16x8ReplaceLane | O::I32x4ReplaceLane | O::I64x2ReplaceLane | O::F32x4ReplaceLane | O::F64x2ReplaceLane | O::TableGrow => Reads::First,
            _ if Self::stores(op) => Reads::Last,
            O::S128Select
            | O::F32x4Qfma
            | O::F32x4Qfms
            | O::F64x2Qfma
            | O::F64x2Qfms
            | O::I8x16RelaxedLaneSelect
            | O::I16x8RelaxedLaneSelect
            | O::I32x4RelaxedLaneSelect
            | O::I64x2RelaxedLaneSelect
            | O::I32x4DotI8x16I7x16AddS => Reads::Last,
            O::S128Load8Lane | O::S128Load16Lane | O::S128Load32Lane | O::S128Load64Lane | O::I8x16Shuffle | O::Select => Reads::Last,
            _ => Reads::No,
        }
    }

    /// Instructions that write no register.
    fn stores(op: Op) -> bool {
        use Op as O;
        matches!(
            op,
            O::I32Store
                | O::I64Store
                | O::F32Store
                | O::F64Store
                | O::I32Store8
                | O::I32Store16
                | O::I64Store8
                | O::I64Store16
                | O::I64Store32
                | O::MemStore
                | O::S128StoreMem
                | O::S128Store8Lane
                | O::S128Store16Lane
                | O::S128Store32Lane
                | O::S128Store64Lane
                | O::TableSet
                | O::GlobalSet
                | O::StructSet
                | O::ArraySet
        )
    }

    /// Memory accesses: whether they also carry a lane.
    fn memory_access(op: Op) -> Option<bool> {
        use Op as O;
        match op {
            O::I32Load
            | O::I64Load
            | O::F32Load
            | O::F64Load
            | O::I32Load8S
            | O::I32Load8U
            | O::I32Load16S
            | O::I32Load16U
            | O::I64Load8S
            | O::I64Load8U
            | O::I64Load16S
            | O::I64Load16U
            | O::I64Load32S
            | O::I64Load32U
            | O::I32Store
            | O::I64Store
            | O::F32Store
            | O::F64Store
            | O::I32Store8
            | O::I32Store16
            | O::I64Store8
            | O::I64Store16
            | O::I64Store32
            | O::S128LoadMem
            | O::S128Load8x8S
            | O::S128Load8x8U
            | O::S128Load16x4S
            | O::S128Load16x4U
            | O::S128Load32x2S
            | O::S128Load32x2U
            | O::S128Load8Splat
            | O::S128Load16Splat
            | O::S128Load32Splat
            | O::S128Load64Splat
            | O::S128StoreMem
            | O::S128Load32Zero
            | O::S128Load64Zero => Some(false),
            _ if lane_access(op) => Some(true),
            _ => None,
        }
    }

    /// Lane operations: the lane follows the opcode.
    fn lane(op: Op) -> bool {
        use Op as O;
        matches!(
            op,
            O::I8x16ExtractLaneS
                | O::I8x16ExtractLaneU
                | O::I16x8ExtractLaneS
                | O::I16x8ExtractLaneU
                | O::I32x4ExtractLane
                | O::I64x2ExtractLane
                | O::F32x4ExtractLane
                | O::F64x2ExtractLane
                | O::I8x16ReplaceLane
                | O::I16x8ReplaceLane
                | O::I32x4ReplaceLane
                | O::I64x2ReplaceLane
                | O::F32x4ReplaceLane
                | O::F64x2ReplaceLane
        )
    }

    /// The operator's code (`prefix << 16 | index` for a prefixed one) and where its immediates start.
    fn raw(&self, at: usize) -> (u32, usize) {
        let b = self.module[at];
        if matches!(b, 0xfb..=0xfe) {
            let (op, n) = Leb::u64(&self.module[at + 1..]);
            ((u32::from(b) << 16) | u32::try_from(op).unwrap_or(0xffff), at + 1 + n)
        } else {
            (u32::from(b), at + 1)
        }
    }
}

/// The lane loads and stores.
fn lane_access(op: Op) -> bool {
    use Op as O;
    matches!(op, O::S128Load8Lane | O::S128Load16Lane | O::S128Load32Lane | O::S128Load64Lane | O::S128Store8Lane | O::S128Store16Lane | O::S128Store32Lane | O::S128Store64Lane)
}

/// The message of the error that asks for a compilation in long mode.
const LONG: &str = "branches out of 16-bit range";
