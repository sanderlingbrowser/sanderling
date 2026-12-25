//! A graph of machine-level nodes to an `llvm.func`: every node is an SSA value, a phi an argument of its block.
//! The nodes only JavaScript has are in `js.rs`.

mod js;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use j8bytecode::Op as Bc;
use j8ir::{Access, B, Graph, Op, Rep, Shared, V, scalar};

use crate::codegen::Generated;

pub use js::Host;

type Lowering<T> = Result<T, String>;

pub struct Lower<'g> {
    g: &'g Graph,
    /// What a JavaScript function runs against; WebAssembly's graphs name all they need.
    host: Option<&'g Host<'g>>,
    out: String,
    /// The blocks that go after all others.
    tail: String,
    temps: u32,
    /// The node being lowered.
    cur: V,
    /// The exits and helper calls so far.
    gen_: Generated,
}

impl<'g> Lower<'g> {
    /// The argument that is the context.
    const CONTEXT: &'static str = "%a0";

    fn new(g: &'g Graph, host: Option<&'g Host<'g>>) -> Self {
        Lower { g, host, out: String::new(), tail: String::new(), temps: 0, cur: 0, gen_: Generated::default() }
    }

    fn head(&mut self, name: &str, words: usize) {
        let params: Vec<String> = (0..words).map(|i| format!("%a{i}: i64")).collect();
        let _ = writeln!(self.out, "  llvm.func @{name}({}) -> i64 {{", params.join(", "));
    }

    /// The `llvm.func @name` of a WebAssembly function's graph, which takes `Graph::entry_regs` words and gives one.
    pub fn wasm(name: &str, g: &'g Graph) -> Lowering<String> {
        let mut me = Lower::new(g, None);
        me.head(name, g.entry_regs);
        if g.blocks.iter().flat_map(|b| &b.insts).any(|&v| matches!(g.op(v), Op::File(_))) {
            let words = me.int(Rep::I64, g.file as u64);
            let p = me.temp(&format!("llvm.alloca {words} x i64 : (i64) -> !llvm.ptr"));
            let _ = writeln!(me.out, "    %file = llvm.ptrtoint {p} : !llvm.ptr to i64");
        }
        me.blocks()?;
        me.out.push_str("  }\n");
        Ok(me.out)
    }

    /// The blocks control can reach, in order: the entry first, those that leave last.
    fn blocks(&mut self) -> Lowering<()> {
        let g = self.g;
        let mut reached = alloc::vec![false; g.blocks.len()];
        let mut work = alloc::vec![0];
        while let Some(b) = work.pop() {
            if !core::mem::replace(&mut reached[b as usize], true) {
                work.extend(g.succs(b));
            }
        }
        for cold in [false, true] {
            for (b, block) in g.blocks.iter().enumerate() {
                let at = u32::try_from(b).map_err(|_| "too many blocks")?;
                if reached[b] && block.cold == cold && !self.passes(at) {
                    self.block(at)?;
                }
            }
        }
        let tail = core::mem::take(&mut self.tail);
        self.out.push_str(&tail);
        Ok(())
    }

    /// Whether block `b` only goes on to another, so that what branches to it can go there.
    fn passes(&self, b: B) -> bool {
        let block = &self.g.blocks[b as usize];
        let [only] = block.insts[..] else { return false };
        let Op::Jump(_) = self.g.op(only) else { return false };
        // Both ways of a branch to one block with different arguments stay apart.
        let [p] = block.preds[..] else { return false };
        match self.g.blocks[p as usize].insts.last().map(|&v| self.g.op(v)) {
            Some(Op::Branch(_, x, y)) => self.beyond(*x) != self.beyond(*y),
            _ => false,
        }
    }

    /// Where a block that is only a jump goes; else the block.
    fn beyond(&self, b: B) -> B {
        match self.g.blocks[b as usize].insts[..] {
            [only] => match self.g.op(only) {
                Op::Jump(t) => *t,
                _ => b,
            },
            _ => b,
        }
    }

    fn block(&mut self, b: B) -> Lowering<()> {
        let g = self.g;
        let insts = &g.blocks[b as usize].insts;
        if b != 0 {
            let args: Vec<String> = self.phis(b).map(|v| Ok(format!("{}: {}", self.name(v), Self::ty(g.rep(v))?))).collect::<Lowering<_>>()?;
            let _ = if args.is_empty() { writeln!(self.out, "  ^b{b}:") } else { writeln!(self.out, "  ^b{b}({}):", args.join(", ")) };
        }
        for &v in insts {
            self.cur = v;
            self.node(b, v)?;
        }
        Ok(())
    }

    fn phis(&self, b: B) -> impl Iterator<Item = V> + use<'g> {
        let g = self.g;
        g.blocks[b as usize].insts.iter().copied().filter(move |&v| matches!(g.op(v), Op::Phi(_)))
    }

    /// The successor `t` of block `from`, with the arguments it takes from there.
    fn edge(&mut self, from: B, t: B) -> Lowering<String> {
        let (from, t) = if self.passes(t) { (t, self.beyond(t)) } else { (from, t) };
        let mut phis = self.phis(t).peekable();
        if phis.peek().is_none() {
            return Ok(format!("^b{t}"));
        }
        let at = self.g.blocks[t as usize].preds.iter().position(|&p| p == from).ok_or_else(|| format!("b{from} is not before b{t}"))?;
        let (mut args, mut tys) = (Vec::new(), Vec::new());
        for phi in phis {
            let Op::Phi(ins) = self.g.op(phi) else { continue };
            let v = *ins.get(at).ok_or_else(|| format!("v{phi} has no value from b{from}"))?;
            args.push(self.typed(v, self.g.rep(phi)));
            tys.push(Self::ty(self.g.rep(phi))?);
        }
        Ok(format!("^b{t}({} : {})", args.join(", "), tys.join(", ")))
    }

    // ---- text ----

    fn name(&self, v: V) -> String {
        let argument = match (self.g.op(v), self.host) {
            (op, Some(host)) => host.argument(op),
            (Op::Param(i), None) => Some(*i as usize),
            _ => None,
        };
        argument.map_or_else(|| format!("%v{v}"), |i| format!("%a{i}"))
    }

    fn ty(rep: Rep) -> Lowering<&'static str> {
        Ok(match rep {
            Rep::I32 => "i32",
            // A JavaScript value, and the address of an object or a context.
            Rep::I64 | Rep::Word | Rep::Ptr | Rep::Ctx => "i64",
            Rep::F32 => "f32",
            Rep::F64 => "f64",
            Rep::Bool => "i1",
            Rep::None => return Err("a node without a value where one is needed".into()),
        })
    }

    /// The integer type of the width of `rep`.
    fn integer(rep: Rep) -> Rep {
        match rep {
            Rep::F32 => Rep::I32,
            Rep::F64 => Rep::I64,
            r => r,
        }
    }

    fn stmt(&mut self, text: &str) {
        let _ = writeln!(self.out, "    {text}");
    }

    fn temp(&mut self, text: &str) -> String {
        self.temps += 1;
        let t = format!("%t{}", self.temps);
        let _ = writeln!(self.out, "    {t} = {text}");
        t
    }

    /// An integer constant.
    fn int(&mut self, rep: Rep, bits: u64) -> String {
        let text = Self::int_text(rep, bits);
        self.temp(&text)
    }

    fn int_text(rep: Rep, bits: u64) -> String {
        match rep {
            Rep::I32 => format!("llvm.mlir.constant({} : i32) : i32", (bits as u32).cast_signed()),
            _ => format!("llvm.mlir.constant({} : i64) : i64", bits.cast_signed()),
        }
    }

    /// A constant of a number type.
    fn constant(&mut self, rep: Rep, bits: u64) -> Lowering<String> {
        let i = self.int(Self::integer(rep), bits);
        if matches!(rep, Rep::I32 | Rep::I64) {
            return Ok(i);
        }
        Ok(self.temp(&format!("llvm.bitcast {i} : {} to {}", Self::ty(Self::integer(rep))?, Self::ty(rep)?)))
    }

    fn pointer(&mut self, base: &str, off: i32) -> String {
        if off == 0 {
            return self.temp(&format!("llvm.inttoptr {base} : i64 to !llvm.ptr"));
        }
        let k = self.int(Rep::I64, i64::from(off).cast_unsigned());
        let a = self.temp(&format!("llvm.add {base}, {k} : i64"));
        self.temp(&format!("llvm.inttoptr {a} : i64 to !llvm.ptr"))
    }

    // ---- nodes ----

    fn node(&mut self, b: B, v: V) -> Lowering<()> {
        let g = self.g;
        let rep = g.rep(v);
        let text = match g.op(v) {
            Op::Phi(_) => return Ok(()),
            Op::Param(_) if self.host.is_none() => return Ok(()),
            Op::Bits(k) => match rep {
                Rep::I32 | Rep::I64 => Self::int_text(rep, *k),
                _ => {
                    let i = self.int(Self::integer(rep), *k);
                    format!("llvm.bitcast {i} : {} to {}", Self::ty(Self::integer(rep))?, Self::ty(rep)?)
                }
            },
            Op::Cast(x) => self.cast(&self.name(*x), g.rep(*x), rep)?,
            Op::Scalar(op, x, y) => self.scalar(*op, *x, *y)?,
            Op::Select(c, x, y) => format!("llvm.select {}, {}, {} : i1, {}", self.name(*c), self.name(*x), self.name(*y), Self::ty(rep)?),
            Op::Load(access, p, off) => {
                let p = self.pointer(&self.name(*p), *off);
                let (memory, ty) = (Self::memory(*access)?, Self::ty(access.rep)?);
                if memory == ty {
                    format!("llvm.load {p} : !llvm.ptr -> {ty}")
                } else {
                    let x = self.temp(&format!("llvm.load {p} : !llvm.ptr -> {memory}"));
                    format!("llvm.{} {x} : {memory} to {ty}", if access.signed { "sext" } else { "zext" })
                }
            }
            Op::Charge(n) => {
                let budget = self.shared(Shared::BUDGET);
                let n = self.int(Rep::I64, u64::from(*n));
                let left = self.temp(&format!("llvm.sub {budget}, {n} : i64"));
                self.set_shared(Shared::BUDGET, &left);
                return Ok(());
            }
            Op::Budget => {
                let p = self.pointer(Self::CONTEXT, Shared::BUDGET);
                format!("llvm.load volatile {p} : !llvm.ptr -> i64")
            }
            Op::Store(access, p, off, x) => {
                let (memory, ty) = (Self::memory(*access)?, Self::ty(access.rep)?);
                let mut x = self.name(*x);
                if memory != ty {
                    x = self.temp(&format!("llvm.trunc {x} : {ty} to {memory}"));
                }
                let p = self.pointer(&self.name(*p), *off);
                self.stmt(&format!("llvm.store {x}, {p} : {memory}, !llvm.ptr"));
                return Ok(());
            }
            Op::File(i) => {
                let k = self.int(Rep::I64, u64::from(*i) * 8);
                format!("llvm.add %file, {k} : i64")
            }
            Op::CallAddress(f, args) => {
                let p = self.pointer(&self.name(*f), 0);
                let names: Vec<String> = args.iter().map(|a| self.name(*a)).collect();
                format!("llvm.call {p}({}) : !llvm.ptr, ({}) -> i64", names.join(", "), alloc::vec!["i64"; args.len()].join(", "))
            }
            Op::Jump(t) => {
                let t = self.edge(b, *t)?;
                self.stmt(&format!("llvm.br {t}"));
                return Ok(());
            }
            Op::Branch(c, x, y) => {
                return self.branch(b, *c, *x, *y);
            }
            Op::Exit(x) => {
                self.stmt(&format!("llvm.return {} : i64", self.name(*x)));
                return Ok(());
            }
            _ => return self.js_node(v),
        };
        let _ = writeln!(self.out, "    %v{v} = {text}");
        Ok(())
    }

    /// The type of an access in memory.
    fn memory(access: Access) -> Lowering<&'static str> {
        if access == (Access { signed: access.signed, ..Access::whole(access.rep) }) {
            return Self::ty(access.rep);
        }
        Ok(match access.bytes {
            1 => "i8",
            2 => "i16",
            4 => "i32",
            n => return Err(format!("an access of {n} bytes")),
        })
    }

    /// The bits of `x` at another type.
    fn cast(&mut self, x: &str, from: Rep, to: Rep) -> Lowering<String> {
        let (fi, ti) = (Self::integer(from), Self::integer(to));
        let (f, t) = (Self::ty(fi)?, Self::ty(ti)?);
        if fi == ti {
            return Ok(format!("llvm.bitcast {x} : {} to {}", Self::ty(from)?, Self::ty(to)?));
        }
        let i = if from == fi { x.into() } else { self.temp(&format!("llvm.bitcast {x} : {} to {f}", Self::ty(from)?)) };
        let i = match (fi, ti) {
            (Rep::I64, Rep::I32) => format!("llvm.trunc {i} : i64 to i32"),
            (Rep::Bool, _) | (Rep::I32, Rep::I64) => format!("llvm.zext {i} : {f} to {t}"),
            _ => return Err(format!("{from:?} as {to:?}")),
        };
        if to == ti {
            return Ok(i);
        }
        let i = self.temp(&i);
        Ok(format!("llvm.bitcast {i} : {t} to {}", Self::ty(to)?))
    }

    fn scalar(&mut self, op: Bc, x: V, y: Option<V>) -> Lowering<String> {
        use Bc as O;
        let (_, to) = scalar(op).ok_or_else(|| format!("{op:?} is not a scalar instruction"))?;
        let from = self.g.rep(x);
        let t = Self::ty(from)?;
        let a = self.name(x);
        let b = y.map_or_else(String::new, |y| self.name(y));
        if let Some(name) = Self::binary(op) {
            return Ok(format!("llvm.{name} {a}, {b} : {t}"));
        }
        if let Some(p) = Self::int_predicate(op) {
            return Ok(format!("llvm.icmp \"{p}\" {a}, {b} : {t}"));
        }
        if let Some(p) = Self::float_predicate(op) {
            return Ok(format!("llvm.fcmp \"{p}\" {a}, {b} : {t}"));
        }
        if let Some(name) = Self::unary(op) {
            return Ok(format!("llvm.intr.{name}({a}) : ({t}) -> {t}"));
        }
        if let Some(name) = Self::conversion(op) {
            return Ok(format!("llvm.{name} {a} : {t} to {}", Self::ty(to)?));
        }
        Ok(match op {
            O::Eqz | O::Eqz64 | O::RefIsNull => {
                let z = self.int(from, 0);
                format!("llvm.icmp \"eq\" {a}, {z} : {t}")
            }
            O::Shl32 | O::Shl64 | O::Sar32 | O::Sar64 | O::Shr32 | O::Shr64 => {
                let s = self.count(y, from, false)?;
                let name = match op {
                    O::Shl32 | O::Shl64 => "shl",
                    O::Sar32 | O::Sar64 => "ashr",
                    _ => "lshr",
                };
                format!("llvm.{name} {a}, {s} : {t}")
            }
            O::Rotl | O::Rotl64 | O::Rotr | O::Rotr64 => {
                let left = matches!(op, O::Rotl | O::Rotl64);
                let (l, r) = (self.count(y, from, !left)?, self.count(y, from, left)?);
                let l = self.temp(&format!("llvm.shl {a}, {l} : {t}"));
                let r = self.temp(&format!("llvm.lshr {a}, {r} : {t}"));
                format!("llvm.or {l}, {r} : {t}")
            }
            O::Sext8 | O::Sext16 | O::Sext8To64 | O::Sext16To64 | O::Sext32To64 => {
                let n = match op {
                    O::Sext8 | O::Sext8To64 => "i8",
                    O::Sext16 | O::Sext16To64 => "i16",
                    _ => "i32",
                };
                let x = self.temp(&format!("llvm.trunc {a} : {t} to {n}"));
                format!("llvm.sext {x} : {n} to {t}")
            }
            O::FNeg | O::FAbs | O::FCopySign | O::F32Neg | O::F32Abs | O::F32CopySign => self.sign(op, from, &a, &b)?,
            O::Clz | O::Clz64 => format!("\"llvm.intr.ctlz\"({a}) <{{is_zero_poison = false}}> : ({t}) -> {t}"),
            O::Ctz | O::Ctz64 => format!("\"llvm.intr.cttz\"({a}) <{{is_zero_poison = false}}> : ({t}) -> {t}"),
            O::FMin | O::F32Min => format!("llvm.intr.minimum({a}, {b}) : ({t}, {t}) -> {t}"),
            O::FMax | O::F32Max => format!("llvm.intr.maximum({a}, {b}) : ({t}, {t}) -> {t}"),
            O::Popcnt | O::Popcnt64 => self.popcount(&a, from)?,
            O::I32SConvertSatF32 | O::I32SConvertSatF64 | O::I64SConvertSatF32 | O::I64SConvertSatF64 => self.saturate(&a, from, to, true)?,
            O::I32UConvertSatF32 | O::I32UConvertSatF64 | O::I64UConvertSatF32 | O::I64UConvertSatF64 => self.saturate(&a, from, to, false)?,
            _ => return Err(format!("{op:?} has no lowering")),
        })
    }

    fn binary(op: Bc) -> Option<&'static str> {
        use Bc as O;
        Some(match op {
            O::Add32 | O::Add64 => "add",
            O::Sub32 | O::Sub64 => "sub",
            O::Mul32 | O::Mul64 => "mul",
            O::And32 | O::And64 => "and",
            O::Or32 | O::Or64 => "or",
            O::Xor32 | O::Xor64 => "xor",
            O::DivS | O::DivS64 => "sdiv",
            O::DivU | O::DivU64 => "udiv",
            O::RemS | O::RemS64 => "srem",
            O::RemU | O::RemU64 => "urem",
            O::FAdd | O::F32Add => "fadd",
            O::FSub | O::F32Sub => "fsub",
            O::FMul | O::F32Mul => "fmul",
            O::FDiv | O::F32Div => "fdiv",
            _ => return None,
        })
    }

    fn int_predicate(op: Bc) -> Option<&'static str> {
        use Bc as O;
        Some(match op {
            O::Seq32 | O::Seq64 | O::RefEq => "eq",
            O::Sne32 | O::Sne64 => "ne",
            O::Slt32 | O::Slt64 => "slt",
            O::SltU | O::SltU64 => "ult",
            O::Sgt32 | O::Sgt64 => "sgt",
            O::SgtU | O::SgtU64 => "ugt",
            O::Sle32 | O::Sle64 => "sle",
            O::SleU | O::SleU64 => "ule",
            O::Sge32 | O::Sge64 => "sge",
            O::SgeU | O::SgeU64 => "uge",
            _ => return None,
        })
    }

    fn float_predicate(op: Bc) -> Option<&'static str> {
        use Bc as O;
        Some(match op {
            O::FEq | O::F32Eq => "oeq",
            O::FNe | O::F32Ne => "une",
            O::FLt | O::F32Lt => "olt",
            O::FGt | O::F32Gt => "ogt",
            O::FLe | O::F32Le => "ole",
            O::FGe | O::F32Ge => "oge",
            _ => return None,
        })
    }

    fn unary(op: Bc) -> Option<&'static str> {
        use Bc as O;
        Some(match op {
            O::FSqrt | O::F32Sqrt => "sqrt",
            O::FCeil | O::F32Ceil => "ceil",
            O::FFloor | O::F32Floor => "floor",
            O::FTrunc | O::F32Trunc => "trunc",
            O::FNearest | O::F32Nearest => "roundeven",
            _ => return None,
        })
    }

    fn conversion(op: Bc) -> Option<&'static str> {
        use Bc as O;
        Some(match op {
            O::WrapI64 => "trunc",
            O::ExtendI32S => "sext",
            O::ExtendI32U => "zext",
            O::F32SConvertI32 | O::F32SConvertI64 | O::F64SConvertI32 | O::F64SConvertI64 => "sitofp",
            O::F32UConvertI32 | O::F32UConvertI64 | O::F64UConvertI32 | O::F64UConvertI64 => "uitofp",
            O::F32ConvertF64 => "fptrunc",
            O::F64ConvertF32 => "fpext",
            O::I32SConvertF32 | O::I32SConvertF64 | O::I64SConvertF32 | O::I64SConvertF64 => "fptosi",
            O::I32UConvertF32 | O::I32UConvertF64 | O::I64UConvertF32 | O::I64UConvertF64 => "fptoui",
            O::I32ReinterpretF32 | O::F32ReinterpretI32 | O::I64ReinterpretF64 | O::F64ReinterpretI64 => "bitcast",
            _ => return None,
        })
    }

    /// The shift count `y`, or the width minus it, modulo the width.
    fn count(&mut self, y: Option<V>, rep: Rep, back: bool) -> Lowering<String> {
        let y = y.ok_or("a shift without a count")?;
        let mask = if rep == Rep::I32 { 31 } else { 63 };
        if let Op::Bits(k) = self.g.op(y) {
            let k = if back { k.wrapping_neg() } else { *k };
            return Ok(self.int(rep, k & mask));
        }
        let t = Self::ty(rep)?;
        let mut s = self.name(y);
        if back {
            let z = self.int(rep, 0);
            s = self.temp(&format!("llvm.sub {z}, {s} : {t}"));
        }
        let m = self.int(rep, mask);
        Ok(self.temp(&format!("llvm.and {s}, {m} : {t}")))
    }

    /// `neg`, `abs` and `copysign` on the bits: a NaN keeps its payload.
    fn sign(&mut self, op: Bc, rep: Rep, a: &str, b: &str) -> Lowering<String> {
        let it = Self::integer(rep);
        let (f, i) = (Self::ty(rep)?, Self::ty(it)?);
        let sign = if it == Rep::I32 { 0x8000_0000 } else { 1 << 63 };
        let x = self.temp(&format!("llvm.bitcast {a} : {f} to {i}"));
        let bits = if matches!(op, Bc::FNeg | Bc::F32Neg) {
            let s = self.int(it, sign);
            self.temp(&format!("llvm.xor {x}, {s} : {i}"))
        } else {
            let m = self.int(it, !sign);
            let magnitude = self.temp(&format!("llvm.and {x}, {m} : {i}"));
            if matches!(op, Bc::FAbs | Bc::F32Abs) {
                magnitude
            } else {
                let y = self.temp(&format!("llvm.bitcast {b} : {f} to {i}"));
                let s = self.int(it, sign);
                let s = self.temp(&format!("llvm.and {y}, {s} : {i}"));
                self.temp(&format!("llvm.or {magnitude}, {s} : {i}"))
            }
        };
        Ok(format!("llvm.bitcast {bits} : {i} to {f}"))
    }

    /// The set bits of `x`, in a few shifts and masks: A64 has no scalar `cnt`.
    fn popcount(&mut self, x: &str, rep: Rep) -> Lowering<String> {
        let t = Self::ty(rep)?;
        let one = self.int(rep, 1);
        let two = self.int(rep, 2);
        let four = self.int(rep, 4);
        let k1 = self.int(rep, 0x5555_5555_5555_5555);
        let k2 = self.int(rep, 0x3333_3333_3333_3333);
        let k4 = self.int(rep, 0x0F0F_0F0F_0F0F_0F0F);
        let ones = self.int(rep, 0x0101_0101_0101_0101);
        let top = self.int(rep, if rep == Rep::I32 { 24 } else { 56 });
        let s = self.temp(&format!("llvm.lshr {x}, {one} : {t}"));
        let s = self.temp(&format!("llvm.and {s}, {k1} : {t}"));
        let x = self.temp(&format!("llvm.sub {x}, {s} : {t}"));
        let l = self.temp(&format!("llvm.and {x}, {k2} : {t}"));
        let s = self.temp(&format!("llvm.lshr {x}, {two} : {t}"));
        let r = self.temp(&format!("llvm.and {s}, {k2} : {t}"));
        let x = self.temp(&format!("llvm.add {l}, {r} : {t}"));
        let s = self.temp(&format!("llvm.lshr {x}, {four} : {t}"));
        let x = self.temp(&format!("llvm.add {x}, {s} : {t}"));
        let x = self.temp(&format!("llvm.and {x}, {k4} : {t}"));
        let x = self.temp(&format!("llvm.mul {x}, {ones} : {t}"));
        Ok(format!("llvm.lshr {x}, {top} : {t}"))
    }

    /// The float `x` truncated to an integer: 0 for NaN and the nearest bound for what does not fit. It is clamped as
    /// a float first, so that the result is right however the conversion is selected.
    fn saturate(&mut self, x: &str, from: Rep, to: Rep, signed: bool) -> Lowering<String> {
        let (f, t) = (Self::ty(from)?, Self::ty(to)?);
        let width: u32 = if to == Rep::I32 { 32 } else { 64 };
        let magnitude = if signed { width - 1 } else { width };
        // Both are exact in either float type.
        let high = 2f64.powi(magnitude.cast_signed());
        let min = if signed { -high } else { 0.0 };
        let single = from == Rep::F32;
        let bits = |v: f64| if single { u64::from((v as f32).to_bits()) } else { v.to_bits() };
        // The largest float below the bound.
        let max = if single { f64::from((high as f32).next_down()) } else { high.next_down() };
        let (zero, min, max) = (self.constant(from, 0)?, self.constant(from, bits(min))?, self.constant(from, bits(max))?);
        let nan = self.temp(&format!("llvm.fcmp \"uno\" {x}, {x} : {f}"));
        let y = self.temp(&format!("llvm.select {nan}, {zero}, {x} : i1, {f}"));
        let low = self.temp(&format!("llvm.fcmp \"olt\" {y}, {min} : {f}"));
        let y = self.temp(&format!("llvm.select {low}, {min}, {y} : i1, {f}"));
        let above = self.temp(&format!("llvm.fcmp \"ogt\" {y}, {max} : {f}"));
        let r = self.temp(&format!("llvm.{} {y} : {f} to {t}", if signed { "fptosi" } else { "fptoui" }));
        let top = self.int(to, u64::MAX >> (64 - magnitude));
        Ok(format!("llvm.select {above}, {top}, {r} : i1, {t}"))
    }
}
