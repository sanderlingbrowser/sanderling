use alloc::vec::Vec;

use j8framework::{FuncId, ShapeKey};

use crate::Access;

pub type V = u32;

pub type B = u32;

pub type Fs = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rep {
    None,
    I32,
    I64,
    F32,
    F64,
    Ctx,
    Word,
    Ptr,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    Mod,
    And,
    Or,
    Xor,
    Shl,
    Sar,
    Shr,
}

impl IntOp {
    pub fn total(self) -> bool {
        matches!(self, IntOp::And | IntOp::Or | IntOp::Xor | IntOp::Shl | IntOp::Sar)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// What a named store does: `DefineNamed`, or an assignment in strict or sloppy code (the instruction decides, not the
/// function: a class body inside sloppy code is strict).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Define,
    Strict,
    Sloppy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Helper {
    Call,
    Construct,
    GetNamed(FuncId, u32),
    SetNamed(FuncId, u32, Store),
    CreateClosure(FuncId, u32),
    CreateContext(j8framework::ShapeId, u32),
    ObjectLiteral(FuncId, u32),
    RegExpLiteral(FuncId, u32, u32),
    Constant(FuncId, u32),
    ModF,
    ToBoolean,
    StoreCell,
    /// Global load by the instruction at a pc of a function, inside `typeof` or not.
    LoadGlobal(FuncId, u32, bool),
    /// Global store by the instruction at a pc of a function.
    StoreGlobal(FuncId, u32),
    GlobalProbe(u32),
    Binary(j8framework::BinaryOp),
    Concat,
    Compare(j8framework::CompareOp),
    StrictEquals,
    Alloc(u32),
    Direct(u32, j8framework::FastOut),
    InlinePush(u32),
    GetKeyed,
    SetKeyed(bool),
    Unary(j8framework::UnaryOp),
    /// `ToNumeric(a) + n` in `a`'s numeric type (`++` / `--`, also on BigInt).
    Increment(i8),
    /// `ToNumeric(a)`: a Number, or a BigInt as it is.
    ToNumeric,
    LooseEquals,
    InstanceOf,
}

impl Helper {
    pub fn throws(self) -> bool {
        matches!(
            self,
            Helper::Call
                | Helper::Construct
                | Helper::GetNamed(..)
                | Helper::SetNamed(..)
                | Helper::GetKeyed
                | Helper::SetKeyed(_)
                | Helper::Unary(_)
                | Helper::Increment(_)
                | Helper::ToNumeric
                | Helper::LooseEquals
                | Helper::InstanceOf
                | Helper::LoadGlobal(..)
                | Helper::StoreGlobal(..)
                | Helper::GlobalProbe(_)
                | Helper::Binary(_)
                | Helper::Concat
                | Helper::Compare(_)
                | Helper::Direct(..)
                | Helper::InlinePush(_)
                | Helper::RegExpLiteral(..)
        )
    }

    pub fn rep(self) -> Rep {
        match self {
            Helper::ModF | Helper::Direct(_, j8framework::FastOut::Number) | Helper::InlinePush(_) => Rep::F64,
            Helper::ToBoolean | Helper::Compare(_) | Helper::StrictEquals | Helper::LooseEquals | Helper::InstanceOf | Helper::Direct(_, j8framework::FastOut::Bool) => Rep::Bool,
            Helper::Alloc(_) => Rep::Ptr,
            Helper::SetNamed(..) | Helper::SetKeyed(_) | Helper::StoreCell | Helper::StoreGlobal(..) => Rep::None,
            _ => Rep::Word,
        }
    }
}

#[derive(Clone)]
pub enum Op {
    I32(i32),
    F64(f64),
    Word(u64),
    Param(u32),
    Callee,
    Phi(Vec<V>),
    Int(IntOp, V, V, Option<Fs>),
    Float(FloatOp, V, V),
    IntToFloat(V),
    BoxInt(V),
    BoxFloat(V),
    BoxBool(V),
    BoxPtr(V, u64),
    UnboxInt(V, Fs),
    UnboxFloat(V, Fs),
    FloatToInt(V, Fs),
    CheckObject(V, Fs),
    CheckString(V, Fs),
    CheckNotHole(V, Fs),
    CheckNotLazy(V, Fs),
    CheckFunc(V, FuncId, Fs),
    CheckNative(V, u64, Fs),
    CheckShape(V, Option<ShapeKey>, Fs),
    Check(V, bool, Fs),
    CmpInt(Cond, V, V),
    CmpFloat(Cond, V, V),
    CmpWord(Cond, V, V),
    LoadWord(V, i32),
    Load32(V, i32),
    LoadPtr(V, i32),
    LoadRaw(V, i32),
    StoreCell(V, i32, V),
    StoreCellAddr(V, u32),
    ContextCell(V, u32),
    Call(Helper, Vec<V>, Option<Fs>),
    CallJit(u32, V, V, Vec<V>, Fs),
    Untag(V),
    CtxField(i32),
    Enter(Fs),
    Global(u32, Option<FuncId>, Fs),
    Poll(Fs),
    /// Takes the price of bytecode instructions that ran from the budget, the first word of the context (`Shared::budget`,
    /// `WasmCtx::budget`), without looking at what is left.
    Charge(u32),
    /// What is left of the budget: read anew each time.
    Budget,
    /// A global was stored in place: what is cached of globals (`Shared::epoch`) no longer holds.
    GlobalStored,
    Jump(B),
    Branch(V, B, B),
    Return(V, u32),
    Deopt(Fs),
    /// These bits, as a value of the instruction's type.
    Bits(u64),
    /// The same bits as the instruction's type: the low ones when it is narrower, zero-extended when it is wider.
    Cast(V),
    /// A scalar instruction (`scalar`) that does not trap on these operands; a comparison gives a `Bool`.
    Scalar(j8bytecode::Op, V, Option<V>),
    /// The second when the `Bool` is set, else the third.
    Select(V, V, V),
    /// The value at an address and an offset.
    Load(Access, V, i32),
    Store(Access, V, i32, V),
    /// The address of a word of the frame's register file.
    File(u32),
    /// Calls the machine code at an address with words, for a word.
    CallAddress(V, Vec<V>),
    /// Leaves machine code with this word.
    Exit(V),
}

impl Op {
    pub fn is_terminator(&self) -> bool {
        matches!(self, Op::Jump(_) | Op::Branch(..) | Op::Return(..) | Op::Deopt(_) | Op::Exit(_))
    }

    pub fn inputs(&self, out: &mut Vec<V>) {
        out.clear();
        match self {
            Op::I32(_)
            | Op::F64(_)
            | Op::Word(_)
            | Op::Param(_)
            | Op::Callee
            | Op::CtxField(_)
            | Op::Poll(_)
            | Op::Charge(_)
            | Op::Budget
            | Op::GlobalStored
            | Op::Enter(_)
            | Op::Global(..)
            | Op::Jump(_)
            | Op::Deopt(_)
            | Op::Bits(_)
            | Op::File(_) => {}
            Op::Phi(v) => out.extend_from_slice(v),
            Op::Int(_, a, b, _) | Op::Float(_, a, b) | Op::CmpInt(_, a, b) | Op::CmpFloat(_, a, b) | Op::CmpWord(_, a, b) | Op::StoreCell(a, _, b) => out.extend([*a, *b]),
            Op::IntToFloat(a)
            | Op::BoxInt(a)
            | Op::BoxFloat(a)
            | Op::BoxBool(a)
            | Op::BoxPtr(a, _)
            | Op::UnboxInt(a, _)
            | Op::UnboxFloat(a, _)
            | Op::FloatToInt(a, _)
            | Op::CheckObject(a, _)
            | Op::CheckString(a, _)
            | Op::CheckNotHole(a, _)
            | Op::CheckNotLazy(a, _)
            | Op::CheckFunc(a, _, _)
            | Op::CheckNative(a, _, _)
            | Op::CheckShape(a, _, _)
            | Op::Check(a, _, _)
            | Op::LoadWord(a, _)
            | Op::Load32(a, _)
            | Op::LoadPtr(a, _)
            | Op::LoadRaw(a, _)
            | Op::StoreCellAddr(a, _)
            | Op::ContextCell(a, _)
            | Op::Untag(a)
            | Op::Branch(a, _, _)
            | Op::Return(a, _)
            | Op::Cast(a)
            | Op::Load(_, a, _)
            | Op::Exit(a) => out.push(*a),
            Op::Store(_, a, _, b) => out.extend([*a, *b]),
            Op::Scalar(_, a, b) => {
                out.push(*a);
                out.extend(*b);
            }
            Op::Select(c, a, b) => out.extend([*c, *a, *b]),
            Op::CallAddress(f, args) => {
                out.push(*f);
                out.extend_from_slice(args);
            }
            Op::Call(_, args, _) => out.extend_from_slice(args),
            Op::CallJit(_, c, t, args, _) => {
                out.extend([*c, *t]);
                out.extend_from_slice(args);
            }
        }
    }

    pub fn map_inputs(&mut self, mut f: impl FnMut(V) -> V) {
        match self {
            Op::I32(_)
            | Op::F64(_)
            | Op::Word(_)
            | Op::Param(_)
            | Op::Callee
            | Op::CtxField(_)
            | Op::Poll(_)
            | Op::Charge(_)
            | Op::Budget
            | Op::GlobalStored
            | Op::Enter(_)
            | Op::Global(..)
            | Op::Jump(_)
            | Op::Deopt(_)
            | Op::Bits(_)
            | Op::File(_) => {}
            Op::Phi(v) => v.iter_mut().for_each(|x| *x = f(*x)),
            Op::Int(_, a, b, _) | Op::Float(_, a, b) | Op::CmpInt(_, a, b) | Op::CmpFloat(_, a, b) | Op::CmpWord(_, a, b) | Op::StoreCell(a, _, b) => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::IntToFloat(a)
            | Op::BoxInt(a)
            | Op::BoxFloat(a)
            | Op::BoxBool(a)
            | Op::BoxPtr(a, _)
            | Op::UnboxInt(a, _)
            | Op::UnboxFloat(a, _)
            | Op::FloatToInt(a, _)
            | Op::CheckObject(a, _)
            | Op::CheckString(a, _)
            | Op::CheckNotHole(a, _)
            | Op::CheckNotLazy(a, _)
            | Op::CheckFunc(a, _, _)
            | Op::CheckNative(a, _, _)
            | Op::CheckShape(a, _, _)
            | Op::Check(a, _, _)
            | Op::LoadWord(a, _)
            | Op::Load32(a, _)
            | Op::LoadPtr(a, _)
            | Op::LoadRaw(a, _)
            | Op::StoreCellAddr(a, _)
            | Op::ContextCell(a, _)
            | Op::Untag(a)
            | Op::Branch(a, _, _)
            | Op::Return(a, _)
            | Op::Cast(a)
            | Op::Load(_, a, _)
            | Op::Exit(a) => *a = f(*a),
            Op::Store(_, a, _, b) => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::Scalar(_, a, b) => {
                *a = f(*a);
                if let Some(b) = b {
                    *b = f(*b);
                }
            }
            Op::Select(c, a, b) => {
                *c = f(*c);
                *a = f(*a);
                *b = f(*b);
            }
            Op::CallAddress(g, args) => {
                *g = f(*g);
                for x in args.iter_mut() {
                    *x = f(*x);
                }
            }
            Op::Call(_, args, _) => args.iter_mut().for_each(|x| *x = f(*x)),
            Op::CallJit(_, c, t, args, _) => {
                *c = f(*c);
                *t = f(*t);
                for x in args.iter_mut() {
                    *x = f(*x);
                }
            }
        }
    }

    pub fn frame_state(&self) -> Option<Fs> {
        match self {
            Op::Int(_, _, _, fs) | Op::Call(_, _, fs) => *fs,
            Op::UnboxInt(_, fs)
            | Op::UnboxFloat(_, fs)
            | Op::FloatToInt(_, fs)
            | Op::CheckObject(_, fs)
            | Op::CheckString(_, fs)
            | Op::CheckNotHole(_, fs)
            | Op::CheckNotLazy(_, fs)
            | Op::CheckFunc(_, _, fs)
            | Op::CheckNative(_, _, fs)
            | Op::CheckShape(_, _, fs)
            | Op::Check(_, _, fs)
            | Op::CallJit(.., fs)
            | Op::Poll(fs)
            | Op::Enter(fs)
            | Op::Global(_, _, fs)
            | Op::Deopt(fs) => Some(*fs),
            _ => None,
        }
    }

    pub fn effectful(&self) -> bool {
        match self {
            Op::Int(op, _, _, fs) => fs.is_some() && !op.total(),
            Op::Call(..) | Op::CallJit(..) | Op::StoreCell(..) | Op::Poll(_) | Op::Charge(_) | Op::Budget | Op::GlobalStored | Op::Enter(_) | Op::Global(..) | Op::Store(..) | Op::CallAddress(..) => {
                true
            }
            Op::UnboxInt(..)
            | Op::UnboxFloat(..)
            | Op::FloatToInt(..)
            | Op::CheckObject(..)
            | Op::CheckString(..)
            | Op::CheckNotHole(..)
            | Op::CheckNotLazy(..)
            | Op::CheckFunc(..)
            | Op::CheckNative(..)
            | Op::CheckShape(..)
            | Op::Check(..) => true,
            o => o.is_terminator(),
        }
    }
}

#[derive(Clone)]
pub struct Inst {
    pub op: Op,
    pub rep: Rep,
    pub block: B,
}

#[derive(Clone, Default)]
pub struct Block {
    pub insts: Vec<V>,
    pub preds: Vec<B>,
    pub loop_header: bool,
    pub cold: bool,
}

#[derive(Clone, Debug)]
pub enum Slot {
    Value(V),
    Virtual(u32),
}

#[derive(Clone)]
pub struct VirtualObject {
    pub proto: V,
    pub shape: Option<ShapeKey>,
    pub fields: Vec<Slot>,
}

/// A frame to rebuild when compiled code deoptimizes: its registers `r0…` (Discussion #153, 5a), the instruction to
/// continue at and, when it constructs, new.target and the constructed `this`.
#[derive(Clone)]
pub struct Frame {
    pub func: FuncId,
    pub pc: u32,
    pub regs: Vec<Slot>,
    pub argc: u32,
    pub construct: Option<(Slot, Slot)>,
}

#[derive(Clone, Default)]
pub struct FrameState {
    pub frames: Vec<Frame>,
    pub objects: Vec<VirtualObject>,
    pub writes: Vec<(V, u32, Slot)>,
    /// The bytecode instructions that ran and are not charged yet.
    pub owed: u32,
}

#[derive(Clone, Default)]
pub struct Graph {
    pub hoisted: Vec<(V, Fs)>,
    pub preheaders: Vec<(B, B, Fs)>,
    pub globals: Vec<(FuncId, u32, u32)>,
    /// The registers of the frame compiled code is entered with: `Param(i)` for `i` below it is `ri`, the next two
    /// are new.target and the constructed `this`.
    pub entry_regs: usize,
    /// The words of the register file in the frame (`Op::File`).
    pub file: usize,
    pub insts: Vec<Inst>,
    pub blocks: Vec<Block>,
    pub states: Vec<FrameState>,
}

impl Graph {
    pub fn add_block(&mut self) -> B {
        self.blocks.push(Block::default());
        u32::try_from(self.blocks.len() - 1).unwrap_or(u32::MAX)
    }

    pub fn push(&mut self, b: B, op: Op, rep: Rep) -> V {
        let v = u32::try_from(self.insts.len()).unwrap_or(u32::MAX);
        self.insts.push(Inst { op, rep, block: b });
        self.blocks[b as usize].insts.push(v);
        v
    }

    pub fn push_phi(&mut self, b: B, inputs: Vec<V>, rep: Rep) -> V {
        let v = u32::try_from(self.insts.len()).unwrap_or(u32::MAX);
        self.insts.push(Inst { op: Op::Phi(inputs), rep, block: b });
        let blk = &mut self.blocks[b as usize];
        let at = blk.insts.iter().position(|&i| !matches!(self.insts[i as usize].op, Op::Phi(_))).unwrap_or(blk.insts.len());
        blk.insts.insert(at, v);
        v
    }

    pub fn rep(&self, v: V) -> Rep {
        self.insts[v as usize].rep
    }

    pub fn op(&self, v: V) -> &Op {
        &self.insts[v as usize].op
    }

    pub fn add_state(&mut self, s: FrameState) -> Fs {
        self.states.push(s);
        u32::try_from(self.states.len() - 1).unwrap_or(u32::MAX)
    }

    pub fn succs(&self, b: B) -> Vec<B> {
        match self.blocks[b as usize].insts.last().map(|&v| &self.insts[v as usize].op) {
            Some(Op::Jump(t)) => alloc::vec![*t],
            Some(Op::Branch(_, t, f)) => alloc::vec![*t, *f],
            _ => Vec::new(),
        }
    }
}

impl Graph {
    pub fn dump(&self) -> alloc::string::String {
        use core::fmt::Write;
        let mut s = alloc::string::String::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if blk.insts.is_empty() {
                continue;
            }
            let _ = writeln!(s, "b{b} preds {:?}{}", blk.preds, if blk.loop_header { " loop" } else { "" });
            for &v in &blk.insts {
                let i = &self.insts[v as usize];
                let op = match &i.op {
                    Op::CheckShape(a, sh, fs) => alloc::format!("CheckShape(v{a}, {:?}, fs{fs})", sh.map(ShapeKey::id)),
                    Op::Call(h, args, fs) => alloc::format!("Call({h:?}, {args:?}, {fs:?})"),
                    o => {
                        let mut ins = Vec::new();
                        o.inputs(&mut ins);
                        let name = alloc::format!("{:?}", core::mem::discriminant(o));
                        let _ = name;
                        alloc::format!("{} {:?}", Self::op_name(o), ins)
                    }
                };
                let _ = writeln!(s, "  v{v}: {:?} = {op}", i.rep);
            }
        }
        s
    }

    fn op_name(o: &Op) -> alloc::string::String {
        match o {
            Op::I32(x) => alloc::format!("I32({x})"),
            Op::F64(x) => alloc::format!("F64({x})"),
            Op::Word(x) => alloc::format!("Word({x:#x})"),
            Op::Param(i) => alloc::format!("Param({i})"),
            Op::Bits(x) => alloc::format!("Bits({x:#x})"),
            Op::Scalar(op, ..) => alloc::format!("{op:?}"),
            Op::Load(a, _, o) => alloc::format!("Load({a:?} +{o})"),
            Op::Store(a, _, o, _) => alloc::format!("Store({a:?} +{o})"),
            Op::File(i) => alloc::format!("File({i})"),
            Op::Int(op, ..) => alloc::format!("Int({op:?})"),
            Op::Float(op, ..) => alloc::format!("Float({op:?})"),
            Op::LoadWord(_, o) => alloc::format!("LoadWord(+{o})"),
            Op::Load32(_, o) => alloc::format!("Load32(+{o})"),
            Op::LoadPtr(_, o) => alloc::format!("LoadPtr(+{o})"),
            Op::LoadRaw(_, o) => alloc::format!("LoadRaw(+{o})"),
            Op::StoreCell(_, o, _) => alloc::format!("StoreCell(+{o})"),
            Op::ContextCell(_, i) => alloc::format!("ContextCell({i})"),
            Op::CheckFunc(_, f, _) => alloc::format!("CheckFunc({f:?})"),
            Op::CheckNative(_, n, _) => alloc::format!("CheckNative({n:#x})"),
            Op::Global(k, e, _) => alloc::format!("Global({k}, {e:?})"),
            Op::CtxField(o) => alloc::format!("CtxField({o})"),
            Op::Jump(t) => alloc::format!("Jump(b{t})"),
            Op::Branch(_, t, f) => alloc::format!("Branch(b{t}, b{f})"),
            Op::CallJit(k, ..) => alloc::format!("CallJit(t{k})"),
            Op::CmpInt(c, ..) | Op::CmpFloat(c, ..) | Op::CmpWord(c, ..) => alloc::format!("Cmp{c:?}"),
            o => {
                let s = alloc::format!("{:?}", o.frame_state());
                let _ = s;
                let full = match o {
                    Op::Phi(_) => "Phi",
                    Op::IntToFloat(_) => "IntToFloat",
                    Op::BoxInt(_) => "BoxInt",
                    Op::BoxFloat(_) => "BoxFloat",
                    Op::BoxBool(_) => "BoxBool",
                    Op::BoxPtr(..) => "BoxPtr",
                    Op::UnboxInt(..) => "UnboxInt",
                    Op::UnboxFloat(..) => "UnboxFloat",
                    Op::FloatToInt(..) => "FloatToInt",
                    Op::CheckObject(..) => "CheckObject",
                    Op::CheckString(..) => "CheckString",
                    Op::CheckNotHole(..) => "CheckNotHole",
                    Op::CheckNotLazy(..) => "CheckNotLazy",
                    Op::Check(..) => "Check",
                    Op::StoreCellAddr(..) => "StoreCellAddr",
                    Op::Untag(_) => "Untag",
                    Op::Poll(_) => "Poll",
                    Op::Charge(_) => "Charge",
                    Op::Budget => "Budget",
                    Op::GlobalStored => "GlobalStored",
                    Op::Enter(_) => "Enter",
                    Op::Return(..) => "Return",
                    Op::Deopt(_) => "Deopt",
                    Op::Callee => "Callee",
                    Op::Cast(_) => "Cast",
                    Op::Select(..) => "Select",
                    Op::CallAddress(..) => "CallAddress",
                    Op::Exit(_) => "Exit",
                    _ => "?",
                };
                full.into()
            }
        }
    }
}
