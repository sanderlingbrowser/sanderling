//! JavaScript as Cranelift's instructions, on the interpreter's frame (`j8executor::Machine`).
//!
//! A register is a word in the frame's window, and what is written goes there at once: whatever else runs finds everything
//! in its place. Within a stretch of code that is only entered at its start, what is known of the registers saves
//! reading and testing them again.
//!
//! Each instruction has its common case here, and the interpreter runs the others, one at a time. That the operands of
//! arithmetic are numbers is not tested first: any other value is, as a number, not a number, and so is what comes out.

use std::collections::BTreeSet;
use std::rc::Rc;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32, F64, I8, I16, I32, I64, I64X2};
use cranelift_codegen::ir::{self, AbiParam, Block, BlockArg, InstBuilder, InstructionData, JumpTableData, MemFlagsData, Opcode, SigRef, Signature, TrapCode, Type, Value, ValueDef};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use j8bytecode::{Arg, Constant, Context, Fmt, Insn, Op, Runtime};
use j8executor::{CacheLayout, CallLayout, Called, Direct, Gives, GlobalLayout, Helpers, Hint, Import, InContext, Machine, MachineCtx, MachineJob, Marked, Reaches, Shapes, Site, Source, What};
use j8framework::{Asks, ElementKind, Forward, Image, Instance, Layout, Native, Places, Reads, ShapeMarks, Shared, ValueBits, ValueTag, Views, Walk};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::facts::{COUNT_BITS, Fact, Facts, Writes};
use crate::sink::Marks;

/// The most instructions of a function: compiling takes longer than it may be worth.
const MOST: usize = 12_000;

/// The most places of typed arrays to keep in a function.
const VIEWS: usize = 16;

/// Among the kinds of views: the length of a typed array of any kind.
const LENGTH: u8 = u8::MAX;

/// The most global variables to keep in a function.
const GLOBALS: usize = 8;

/// The bits of no value.
const NO_VALUE: i64 = -1;

/// The most prototypes to look at for a property.
const ABOVE: u8 = CacheLayout::DEPTH as u8;

/// 2^52 + 2^51: with it added, an integer of less than 51 bits is in the low bits of the number.
pub const TO_INTEGER: f64 = 6_755_399_441_055_744.0;

/// What machine code of functions takes: the context, the number of the entry and the function's data. The window is in the pinned register.
/// It returns whether to leave, and the function's result.
fn entry() -> Signature {
    let mut s = Signature::new(CallConv::Tail);
    s.params = [I64, I32, I64].map(AbiParam::new).into();
    s.returns = [I32, I64].map(AbiParam::new).into();
    s
}

/// What the functions take that make calls for machine code: what [`Helpers::CALL`] does. They return as [`entry`].
fn caller() -> Signature {
    let mut s = entry();
    s.params = [I64, I32, I32, I32, I32].map(AbiParam::new).into();
    s
}

/// What `Launcher::direct` takes: the context and the call. It returns as [`entry`].
fn seeker() -> Signature {
    let mut s = entry();
    s.params = [I64, I64].map(AbiParam::new).into();
    s
}

/// As [`caller`] for the executor's functions, which return a status or an address.
fn helper(convention: CallConv) -> Signature {
    let mut s = Signature::new(convention);
    s.params = caller().params;
    s.returns = vec![AbiParam::new(I64)];
    s
}

fn offset(offset: usize) -> i32 {
    i32::try_from(offset).expect("offsets are small")
}

/// Goes to `other` unless `cond`.
fn need(b: &mut FunctionBuilder<'_>, cond: Value, other: Block) {
    let next = b.create_block();
    b.ins().brif(cond, next, &[], other, &[]);
    b.switch_to_block(next);
}

/// What makes a call as `which` of the [`Helpers`] does. Given the window, `quick` may do so by itself, and goes to the block for the rest if not.
fn calls(
    func: &mut ir::Function,
    frontend: &mut FunctionBuilderContext,
    convention: CallConv,
    target: TargetFrontendConfig,
    which: usize,
    quick: impl FnOnce(&mut FunctionBuilder<'_>, &[Value], Value, Block),
) {
    let trusted = MemFlagsData::trusted();
    func.signature = caller();
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let params = b.block_params(first).to_vec();
    let &[ctx, _, win, argc, ret] = &params[..] else { unreachable!("its five parameters") };
    let before = b.ins().get_pinned_reg(I64);
    // A getter's window is after the registers of the function that runs.
    let from = if which == Helpers::GETTER { argc } else { win };
    let from = b.ins().uextend(I64, from);
    let from = b.ins().ishl_imm_u(from, 3);
    let window = b.ins().iadd(before, from);
    b.ins().set_pinned_reg(window);
    let other = b.create_block();
    b.set_cold_block(other);
    quick(&mut b, &params, window, other);
    b.switch_to_block(other);
    let helpers = b.ins().load(I64, trusted, ctx, offset(MachineCtx::HELPERS));
    let to = b.ins().load(I64, trusted, helpers, offset(which));
    let kind = b.import_signature(helper(convention));
    let call = b.ins().call_indirect(kind, to, &params);
    let code = b.inst_results(call)[0];
    let there = b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, code, i64::from(MachineCtx::LEAVE));
    let (go, done) = (b.create_block(), b.create_block());
    b.ins().brif(there, go, &[], done, &[]);
    b.switch_to_block(go);
    let number = b.ins().load(I32, trusted, ctx, offset(MachineCtx::NUMBER));
    let prepared = b.ins().load(I64, trusted, ctx, offset(MachineCtx::PREPARED));
    let entry = b.import_signature(entry());
    b.ins().return_call_indirect(entry, code, &[ctx, number, prepared]);
    b.switch_to_block(done);
    let status = b.ins().ireduce(I32, code);
    let (back, leaves) = (b.create_block(), b.create_block());
    b.set_cold_block(leaves);
    b.ins().brif(status, leaves, &[], back, &[]);
    b.switch_to_block(leaves);
    // There is no result, and the registers may be elsewhere by now.
    let nothing = b.ins().iconst(I64, 0);
    b.ins().return_(&[status, nothing]);
    b.switch_to_block(back);
    let ret = b.ins().uextend(I64, ret);
    let ret = b.ins().ishl_imm_u(ret, 3);
    let ret = b.ins().iadd(before, ret);
    let result = b.ins().load(I64, trusted, ret, 0);
    b.ins().return_(&[status, result]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// What `Launcher::construct` is.
pub fn construct(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    calls(func, frontend, convention, target, Helpers::CONSTRUCT, |b, _, _, other| {
        b.ins().jump(other, &[]);
    });
}

/// What `Launcher::getter` is. If machine code has put the getter in its place already, that is called as any other function.
pub fn getter(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    calls(func, frontend, convention, target, Helpers::GETTER, |b, params, window, other| {
        let &[ctx, pc, x, registers, ret] = params else { unreachable!("its five parameters") };
        let there = b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
        need(b, there, other);
        let none = b.ins().iconst(I32, 0);
        open(b, &[ctx, pc, registers, none, ret], window, other);
    });
}

/// What `Launcher::call` is: it opens the frame itself for a function that has machine code, and goes there.
pub fn call(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    calls(func, frontend, convention, target, Helpers::CALL, open);
}

/// What `Launcher::direct` is: given the context and a [`Direct`], it opens the frame of the function in the call's window, if it is the one that the
/// last such call went to, and goes to its machine code. What it returns is what [`call`] does.
pub fn direct(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, _: CallConv, target: TargetFrontendConfig) {
    let trusted = MemFlagsData::trusted();
    func.signature = seeker();
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let &[ctx, call] = b.block_params(first) else { unreachable!("its two parameters") };
    let other = b.create_block();
    b.set_cold_block(other);
    let of_call = |b: &mut FunctionBuilder<'_>, at: usize| b.ins().load(I64, trusted, call, offset(at));
    let register = |b: &mut FunctionBuilder<'_>, before: Value, r: Value| {
        let from = b.ins().ishl_imm_u(r, 3);
        b.ins().iadd(before, from)
    };
    let before = b.ins().get_pinned_reg(I64);
    let win = b.ins().uload16(I64, trusted, call, offset(Direct::WIN));
    let window = register(&mut b, before, win);
    let word = b.ins().load(I64, trusted, window, 0);
    let known = of_call(&mut b, Direct::WORD);
    let same = b.ins().icmp(IntCC::Equal, word, known);
    need(&mut b, same, other);
    let wraps = b.ins().load(I8, trusted, call, offset(Direct::WRAPS_THIS));
    let (this, fine) = (b.create_block(), b.create_block());
    b.ins().brif(wraps, this, &[], fine, &[]);
    b.switch_to_block(this);
    let receiver = b.ins().load(I64, trusted, window, 8);
    let kind = b.ins().ushr_imm_u(receiver, i64::from(ValueBits::TAG_SHIFT));
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::OBJECT).cast_signed());
    b.ins().brif(is, fine, &[], other, &[]);
    b.switch_to_block(fine);
    let end = b.ins().uload32(trusted, call, offset(Direct::END));
    let top = register(&mut b, before, end);
    let next = has_room(&mut b, ctx, top, other);
    // The rest of the frame is only written if somebody wants to know.
    b.ins().store(trusted, call, next, offset(CallLayout::NOTE));
    b.ins().store(trusted, next, ctx, offset(MachineCtx::FRAME));
    b.ins().set_pinned_reg(window);
    let known = b.ins().load(I64X2, trusted, call, offset(Direct::KNOWN));
    b.ins().store(trusted, known, ctx, offset(MachineCtx::KNOWN));
    let [enter, data] = [Direct::ENTER, Direct::DATA].map(|at| of_call(&mut b, at));
    let entry = b.import_signature(self::entry());
    let number = b.ins().load(I32, trusted, call, offset(Direct::NUMBER));
    b.ins().return_call_indirect(entry, enter, &[ctx, number, data]);
    // Apart from this, so that what it calls does not need registers saved here.
    b.switch_to_block(other);
    let to = b.ins().load(I64, trusted, ctx, offset(MachineCtx::DIRECT_FAR));
    let kind = b.import_signature(seeker());
    b.ins().return_call_indirect(kind, to, &[ctx, call]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// What `Launcher::direct_far` is: as [`direct`], when it is another function or something is in the way.
pub fn direct_far(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, _: CallConv, target: TargetFrontendConfig) {
    let trusted = MemFlagsData::trusted();
    func.signature = seeker();
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let &[ctx, call] = b.block_params(first) else { unreachable!("its two parameters") };
    let others = b.ins().load(I16, trusted, call, offset(Direct::OTHERS));
    let few = b.ins().icmp_imm_u(IntCC::UnsignedLessThan, others, i64::from(Direct::MANY));
    let (look, rest) = (b.create_block(), b.create_block());
    b.ins().brif(few, look, &[], rest, &[]);
    b.switch_to_block(look);
    let helpers = b.ins().load(I64, trusted, ctx, offset(MachineCtx::HELPERS));
    let to = b.ins().load(I64, trusted, helpers, offset(Helpers::DIRECT));
    let mut careful = Signature::new(CallConv::PreserveAll);
    careful.params.extend(CAREFUL.map(AbiParam::new));
    let kind = b.import_signature(careful);
    let through = b.ins().load(I64, trusted, ctx, offset(MachineCtx::CAREFUL));
    let win = b.ins().uload16(I64, trusted, call, offset(Direct::WIN));
    b.ins().call_indirect(kind, through, &[to, ctx, win, call]);
    b.ins().jump(rest, &[]);
    b.switch_to_block(rest);
    let construct = b.ins().load(I8, trusted, call, offset(Direct::CONSTRUCT));
    let (makes, ready) = (b.create_block(), b.create_block());
    let to = b.append_block_param(ready, I64);
    let calls = b.ins().load(I64, trusted, ctx, offset(MachineCtx::CALL));
    b.ins().brif(construct, makes, &[], ready, &[BlockArg::Value(calls)]);
    // The object that the caller made is not for this one.
    b.switch_to_block(makes);
    let window = b.ins().get_pinned_reg(I64);
    let win = b.ins().uload16(I64, trusted, call, offset(Direct::WIN));
    let from = b.ins().ishl_imm_u(win, 3);
    let window = b.ins().iadd(window, from);
    let argc = b.ins().uload16(I64, trusted, call, offset(Direct::ARGC));
    let from = b.ins().ishl_imm_u(argc, 3);
    let from = b.ins().iadd(window, from);
    let word = b.ins().load(I64, trusted, from, 16);
    b.ins().store(trusted, word, window, 8);
    let constructs = b.ins().load(I64, trusted, ctx, offset(MachineCtx::CONSTRUCT));
    b.ins().jump(ready, &[BlockArg::Value(constructs)]);
    b.switch_to_block(ready);
    let pc = b.ins().load(I32, trusted, call, offset(Direct::PC));
    let [win, argc, ret] = [Direct::WIN, Direct::ARGC, Direct::RET].map(|at| b.ins().uload16(I32, trusted, call, offset(at)));
    let kind = b.import_signature(caller());
    b.ins().return_call_indirect(kind, to, &[ctx, pc, win, argc, ret]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// What `Launcher::append` is: it puts a value at the end of an array that has room for it and is like any other. Given the context, the registers of the value and of
/// the array as [`Helpers::set_places`] has them, the window, and the register with the place or [`MachineCtx::AT_END`]. Gives how many elements there are then,
/// or 0 if nothing was done.
pub fn append(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    let trusted = MemFlagsData::trusted();
    func.signature = Signature::new(convention);
    func.signature.params.extend([I64, I32, I64, I64].map(AbiParam::new));
    func.signature.returns.push(AbiParam::new(I64));
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let &[ctx, places, window, at] = b.block_params(first) else { unreachable!("its four parameters") };
    let other = b.create_block();
    b.set_cold_block(other);
    let register = |b: &mut FunctionBuilder<'_>, r: Value| {
        let from = b.ins().ishl_imm_u(r, 3);
        let from = b.ins().iadd(window, from);
        b.ins().load(I64, trusted, from, 0)
    };
    let places = b.ins().uextend(I64, places);
    let of = b.ins().ushr_imm_u(places, 16);
    let of = register(&mut b, of);
    let object = b.ins().bxor_imm_s(of, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
    let rest = b.ins().ushr_imm_u(object, i64::from(ValueBits::TAG_SHIFT));
    let is = b.ins().icmp_imm_s(IntCC::Equal, rest, 0);
    need(&mut b, is, other);
    let class = b.ins().load(I8, trusted, object, offset(Layout::OBJECT_CLASS));
    let is = b.ins().band_imm_s(class, i64::from(Layout::OBJECT_ARRAY_BIT));
    need(&mut b, is, other);
    let flags = b.ins().load(I8, trusted, object, offset(Layout::OBJECT_FLAGS));
    let not = b.ins().band_imm_s(flags, i64::from(Layout::ARRAY_CLOSED));
    let is = b.ins().icmp_imm_s(IntCC::Equal, not, 0);
    need(&mut b, is, other);
    // Its prototype is the common one, of which it is known that no elements are there or in what that inherits from.
    let proto = b.ins().load(I64, trusted, object, offset(Layout::OBJECT_PROTO));
    let proto = b.ins().band_imm_s(proto, (1 << 48) - 1);
    let [list, known, now] = [MachineCtx::LIST, MachineCtx::PLAIN, MachineCtx::STAMP].map(|at| {
        let place = b.ins().load(I64, trusted, ctx, offset(at));
        b.ins().load(I64, trusted, place, 0)
    });
    let now = b.ins().bor_imm_s(now, i64::MIN);
    let (proto, now) = (b.ins().bxor(proto, list), b.ins().bxor(now, known));
    let not = b.ins().bor(proto, now);
    let is = b.ins().icmp_imm_s(IntCC::Equal, not, 0);
    need(&mut b, is, other);
    let length = b.ins().load(I32, trusted, object, offset(Layout::ARRAY_LEN));
    let (given, last, end) = (b.create_block(), b.create_block(), b.create_block());
    let anywhere = b.ins().icmp_imm_s(IntCC::Equal, at, MachineCtx::AT_END);
    b.ins().brif(anywhere, last, &[], given, &[]);
    // It may be said to be longer than it has elements: then its end is not where they end.
    b.switch_to_block(last);
    let sparse = b.ins().load(I32, trusted, object, offset(Layout::ARRAY_SPARSE_LEN));
    let is = b.ins().icmp(IntCC::UnsignedLessThanOrEqual, sparse, length);
    b.ins().brif(is, end, &[], other, &[]);
    b.switch_to_block(given);
    let at = register(&mut b, at);
    let at = b.ins().bitcast(F64, MemFlagsData::new(), at);
    let float = b.ins().fcvt_from_uint(F64, length);
    let is = b.ins().fcmp(FloatCC::Equal, at, float);
    b.ins().brif(is, end, &[], other, &[]);
    b.switch_to_block(end);
    let i = b.ins().uextend(I64, length);
    let root = b.ins().load(I64, trusted, object, offset(Layout::ARRAY_ROOT));
    let is = b.ins().icmp_imm_s(IntCC::NotEqual, root, 0);
    need(&mut b, is, other);
    let root = b.ins().band_imm_s(root, (1 << 48) - 1);
    let head = b.ins().load(I64, trusted, root, 0);
    let (parted, found) = (b.create_block(), b.create_block());
    let [leaf, place] = [(); 2].map(|()| b.append_block_param(found, I64));
    // That of a store with others below it is below zero.
    let within = b.ins().icmp(IntCC::SignedLessThan, i, head);
    b.ins().brif(within, found, &[root, i].map(BlockArg::Value), parted, &[]);
    b.switch_to_block(parted);
    let is = b.ins().icmp_imm_s(IntCC::SignedLessThan, head, 0);
    need(&mut b, is, other);
    let tail = b.ins().load(I64, trusted, root, offset(Layout::STORE_TAIL));
    let is = b.ins().icmp_imm_s(IntCC::NotEqual, tail, 0);
    need(&mut b, is, other);
    let tail = b.ins().band_imm_s(tail, (1 << 48) - 1);
    let meta = b.ins().load(I64, trusted, root, offset(Layout::STORE_TAIL_META));
    let base = b.ins().band_imm_s(meta, i64::from(u32::MAX));
    let room = b.ins().ushr_imm_u(meta, 32);
    let place_there = b.ins().isub(i, base);
    let within = b.ins().icmp(IntCC::UnsignedLessThan, place_there, room);
    b.ins().brif(within, found, &[tail, place_there].map(BlockArg::Value), other, &[]);
    b.switch_to_block(found);
    let value = b.ins().band_imm_s(places, 0xFFFF);
    let value = register(&mut b, value);
    let to = b.ins().ishl_imm_u(place, CELL);
    let to = b.ins().iadd(leaf, to);
    b.ins().store(trusted, value, to, offset(Layout::STORE_CELLS));
    let more = b.ins().iadd_imm_s(length, 1);
    b.ins().store(trusted, more, object, offset(Layout::ARRAY_LEN));
    let more = b.ins().uextend(I64, more);
    b.ins().return_(&[more]);
    b.switch_to_block(other);
    let none = b.ins().iconst(I64, 0);
    b.ins().return_(&[none]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// What `Launcher::reach` is: it finds an element of an array where machine code does not by itself, in a store of several levels or between gaps. Given the address
/// of the array, a number that is not used, the index and another number that is not. Gives the address for
/// [`Layout::STORE_CELLS`], or 0 if there is no such element.
pub fn reach(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    let trusted = MemFlagsData::trusted();
    func.signature = Signature::new(convention);
    func.signature.params.extend([I64, I32, I64, I64].map(AbiParam::new));
    func.signature.returns.push(AbiParam::new(I64));
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let &[object, _, i, _] = b.block_params(first) else { unreachable!("its four parameters") };
    let (none, gaps, there, step, leaf, below) = (b.create_block(), b.create_block(), b.create_block(), b.create_block(), b.create_block(), b.create_block());
    b.set_cold_block(none);
    let length = b.ins().uload32(trusted, object, offset(Layout::ARRAY_LEN));
    let within = b.ins().icmp(IntCC::UnsignedLessThan, i, length);
    b.ins().brif(within, there, &[], gaps, &[]);
    b.switch_to_block(gaps);
    let flags = b.ins().load(I8, trusted, object, offset(Layout::OBJECT_FLAGS));
    let has = b.ins().band_imm_s(flags, i64::from(Layout::ARRAY_GAPS));
    need(&mut b, has, none);
    // It has room for all elements that it has. Others may not be asked for further down.
    let length = b.ins().uload32(trusted, object, offset(Layout::ARRAY_SPARSE_LEN));
    let within = b.ins().icmp(IntCC::UnsignedLessThan, i, length);
    b.ins().brif(within, there, &[], none, &[]);
    b.switch_to_block(there);
    let root = b.ins().load(I64, trusted, object, offset(Layout::ARRAY_ROOT));
    let rest = b.append_block_param(step, I64);
    let at = b.append_block_param(step, I64);
    b.ins().jump(step, &[root, i].map(BlockArg::Value));
    b.switch_to_block(step);
    let is = b.ins().icmp_imm_s(IntCC::NotEqual, rest, 0);
    need(&mut b, is, none);
    let piece = b.ins().band_imm_s(rest, (1 << 48) - 1);
    let head = b.ins().load(I64, trusted, piece, 0);
    let is = b.ins().icmp_imm_s(IntCC::SignedLessThan, head, 0);
    b.ins().brif(is, below, &[], leaf, &[]);
    b.switch_to_block(below);
    let bits = i64::from(Layout::LEAF_CELLS.trailing_zeros());
    // The marker is above what this looks at.
    let level = b.ins().ireduce(I32, head);
    let shift = b.ins().imul_imm_s(level, bits);
    let which = b.ins().ushr(at, shift);
    let within = b.ins().icmp_imm_s(IntCC::UnsignedLessThan, which, i64::try_from(Layout::LEAF_CELLS).unwrap_or(0));
    need(&mut b, within, none);
    let from = b.ins().ishl_imm_u(which, 3);
    let from = b.ins().iadd(piece, from);
    let kid = b.ins().load(I64, trusted, from, offset(Layout::STORE_CELLS));
    let before = b.ins().ishl(which, shift);
    let left = b.ins().isub(at, before);
    b.ins().jump(step, &[kid, left].map(BlockArg::Value));
    b.switch_to_block(leaf);
    let within = b.ins().icmp(IntCC::UnsignedLessThan, at, head);
    need(&mut b, within, none);
    let place = b.ins().ishl_imm_u(at, CELL);
    let place = b.ins().iadd(piece, place);
    let word = b.ins().load(I64, trusted, place, offset(Layout::STORE_CELLS));
    let is = b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
    need(&mut b, is, none);
    b.ins().return_(&[place]);
    b.switch_to_block(none);
    let nothing = b.ins().iconst(I64, 0);
    b.ins().return_(&[nothing]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// Where the next frame goes, if there is room for it and for registers up to `top`, and time left; goes to `other` if not.
fn has_room(b: &mut FunctionBuilder<'_>, ctx: Value, top: Value, other: Block) -> Value {
    let trusted = MemFlagsData::trusted();
    let limit = b.ins().load(I64, trusted, ctx, offset(MachineCtx::LIMIT));
    let fits = b.ins().icmp(IntCC::UnsignedLessThanOrEqual, top, limit);
    need(b, fits, other);
    let frame = b.ins().load(I64, trusted, ctx, offset(MachineCtx::FRAME));
    let next = b.ins().iadd_imm_s(frame, i64::from(offset(CallLayout::FRAME)));
    let limit = b.ins().load(I64, trusted, ctx, offset(MachineCtx::FRAMES));
    let fits = b.ins().icmp(IntCC::UnsignedLessThan, next, limit);
    need(b, fits, other);
    let here = b.ins().get_stack_pointer(I64);
    let limit = b.ins().load(I64, trusted, ctx, offset(MachineCtx::STACK));
    let fits = b.ins().icmp(IntCC::UnsignedGreaterThan, here, limit);
    need(b, fits, other);
    let tick = b.ins().load(I64, trusted, ctx, offset(MachineCtx::TICK));
    let left = b.ins().load(I64, trusted, tick, 0);
    let left = b.ins().iadd_imm_s(left, -MachineCtx::TURNS);
    let more = b.ins().icmp_imm_s(IntCC::SignedGreaterThan, left, 0);
    need(b, more, other);
    b.ins().store(trusted, left, tick, 0);
    nowhere(b, frame);
    next
}

/// With debug assertions: the place in `frame` is of no use any more, as what comes next says where the call is.
fn nowhere(b: &mut FunctionBuilder<'_>, frame: Value) {
    if cfg!(debug_assertions) {
        let nowhere = b.ins().iconst(I64, CallLayout::NOWHERE);
        for at in [CallLayout::PC, CallLayout::INSN] {
            b.ins().store(MemFlagsData::trusted(), nowhere, frame, offset(at));
        }
    }
}

/// If `call`, of that `kind`, is what `Function.prototype.call` has and the receiver in `window` is a function with machine code, makes the window that of a
/// call of the receiver and starts anew with it. Else goes to `other` with the window as it was.
fn forwarded(b: &mut FunctionBuilder<'_>, params: &[Value], window: Value, (call, kind): (Value, Value), other: Block) {
    let trusted = MemFlagsData::trusted();
    let &[ctx, pc, win, argc, ret] = params else { unreachable!("its five parameters") };
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_NATIVE_TAG));
    need(b, is, other);
    let forward = b.ins().load(I8, trusted, call, offset(Layout::FAST_NATIVE_FORWARD));
    let is = b.ins().icmp_imm_s(IntCC::Equal, forward, i64::from(Forward::Call as u8));
    need(b, is, other);
    need(b, argc, other);
    let target = b.ins().load(I64, trusted, window, 8);
    let object = b.ins().bxor_imm_s(target, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
    let rest = b.ins().ushr_imm_u(object, i64::from(ValueBits::TAG_SHIFT));
    let is = b.ins().icmp_imm_s(IntCC::Equal, rest, 0);
    need(b, is, other);
    let call = b.ins().load(I64, trusted, object, offset(Layout::OBJECT_CALL));
    // Without what it keeps in the upper bits.
    let call = b.ins().ishl_imm_u(call, 16);
    let call = b.ins().ushr_imm_u(call, 16);
    need(b, call, other);
    let kind = b.ins().load(I8, trusted, call, 0);
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_CLOSURE_TAG));
    need(b, is, other);
    let code = b.ins().load(I64, trusted, call, offset(Layout::FAST_CLOSURE + Layout::CLOSURE_CODE));
    need(b, code, other);
    let loaded = b.ins().load(I64, trusted, code, 0);
    let loaded = b.ins().iadd_imm_s(loaded, i64::from(offset(Layout::HANDLE_TO_DATA)));
    let direct = b.ins().load(I64, trusted, loaded, offset(CallLayout::DIRECT));
    need(b, direct, other);
    // The receiver becomes the callee, the first argument the receiver, and each other argument the one before.
    let (turn, done) = (b.create_block(), b.create_block());
    let to = b.append_block_param(turn, I64);
    let count = b.ins().uextend(I64, argc);
    let bytes = b.ins().ishl_imm_u(count, 3);
    let last = b.ins().iadd(window, bytes);
    b.ins().store(trusted, target, window, 0);
    let first = b.ins().iadd_imm_s(window, 8);
    b.ins().jump(turn, &[BlockArg::Value(first)]);
    b.switch_to_block(turn);
    let word = b.ins().load(I64, trusted, to, 8);
    b.ins().store(trusted, word, to, 0);
    let next = b.ins().iadd_imm_s(to, 8);
    let more = b.ins().icmp(IntCC::UnsignedLessThanOrEqual, next, last);
    b.ins().brif(more, turn, &[BlockArg::Value(next)], done, &[]);
    b.switch_to_block(done);
    let from = b.ins().uextend(I64, win);
    let from = b.ins().ishl_imm_u(from, 3);
    let before = b.ins().isub(window, from);
    b.ins().set_pinned_reg(before);
    let argc = b.ins().iadd_imm_s(argc, -1);
    let to = b.ins().load(I64, trusted, ctx, offset(MachineCtx::CALL));
    let kind = b.import_signature(caller());
    b.ins().return_call_indirect(kind, to, &[ctx, pc, win, argc, ret]);
}

/// Opens the frame of the function in `window`, and goes to its machine code; goes to `other` if it has none, or something else is in the way.
fn open(b: &mut FunctionBuilder<'_>, params: &[Value], window: Value, other: Block) {
    let trusted = MemFlagsData::trusted();
    let &[ctx, pc, win, argc, ret] = params else { unreachable!("its five parameters") };
    let again = b.create_block();
    let word = b.append_block_param(again, I64);
    let callee = b.ins().load(I64, trusted, window, 0);
    b.ins().jump(again, &[BlockArg::Value(callee)]);
    b.switch_to_block(again);
    let object = b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
    let rest = b.ins().ushr_imm_u(object, i64::from(ValueBits::TAG_SHIFT));
    let is = b.ins().icmp_imm_s(IntCC::Equal, rest, 0);
    need(b, is, other);
    let call = b.ins().load(I64, trusted, object, offset(Layout::OBJECT_CALL));
    // Without what it keeps in the upper bits.
    let call = b.ins().ishl_imm_u(call, 16);
    let call = b.ins().ushr_imm_u(call, 16);
    need(b, call, other);
    // Most often it is right after the object: what is read from it then need not wait for the object.
    let beside = b.ins().iadd_imm_s(object, Layout::BESIDE);
    let (at, elsewhere) = (b.create_block(), b.create_block());
    let is = b.ins().icmp(IntCC::Equal, call, beside);
    b.ins().brif(is, at, &[BlockArg::Value(beside)], elsewhere, &[]);
    b.switch_to_block(elsewhere);
    b.ins().jump(at, &[BlockArg::Value(call)]);
    b.switch_to_block(at);
    let call = b.append_block_param(at, I64);
    let kind = b.ins().load(I8, trusted, call, 0);
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_CLOSURE_TAG));
    let (closure, bound) = (b.create_block(), b.create_block());
    b.ins().brif(is, closure, &[], bound, &[]);
    // The function that a bound one calls takes its place, as it would in the executor.
    b.switch_to_block(bound);
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_BOUND_TAG));
    let (takes, native) = (b.create_block(), b.create_block());
    b.ins().brif(is, takes, &[], native, &[]);
    b.switch_to_block(native);
    forwarded(b, params, window, (call, kind), other);
    b.switch_to_block(takes);
    let [target, this] = Layout::FAST_BOUND.map(|at| b.ins().load(I64, trusted, call, offset(at)));
    b.ins().store(trusted, target, window, 0);
    b.ins().store(trusted, this, window, 8);
    b.ins().jump(again, &[BlockArg::Value(target)]);
    // Which code it has: that of the last calls is in a table. Functions made in one place all have the same, however many there are.
    b.switch_to_block(closure);
    // One of another realm runs in an execution of its own.
    let owner = b.ins().load(I16, trusted, object, offset(Layout::OBJECT_OWNER));
    let here = b.ins().load(I16, trusted, ctx, offset(MachineCtx::OWNER));
    let same = b.ins().icmp(IntCC::Equal, owner, here);
    need(b, same, other);
    let code = b.ins().load(I64, trusted, call, offset(Layout::FAST_CLOSURE + Layout::CLOSURE_CODE));
    let context = b.ins().load(I64, trusted, call, offset(Layout::FAST_CLOSURE + Layout::CLOSURE_ENV));
    let (low, high) = (b.ins().ushr_imm_u(code, CallLayout::PLACE[0]), b.ins().ushr_imm_u(code, CallLayout::PLACE[1]));
    let place = b.ins().bxor(low, high);
    let place = b.ins().band_imm_u(place, i64::from(offset(CallLayout::CALLEES - 1)));
    let place = b.ins().ishl_imm_u(place, i64::from(CallLayout::CALLEE.trailing_zeros()));
    let table = b.ins().load(I64, trusted, ctx, offset(MachineCtx::CALLEES));
    let entry = b.ins().iadd(table, place);
    let known = b.ins().load(I64, trusted, entry, offset(CallLayout::CALLEE_CODE));
    let same = b.ins().icmp(IntCC::Equal, known, code);
    let (ask, found) = (b.create_block(), b.create_block());
    b.set_cold_block(ask);
    b.ins().brif(same, found, &[], ask, &[]);
    b.switch_to_block(ask);
    need(b, code, other);
    let loaded = b.ins().load(I64, trusted, code, 0);
    let loaded = b.ins().iadd_imm_s(loaded, i64::from(offset(Layout::HANDLE_TO_DATA)));
    let direct = b.ins().load(I64, trusted, loaded, offset(CallLayout::DIRECT));
    need(b, direct, other);
    let prepared = b.ins().load(I64, trusted, loaded, offset(CallLayout::DATA));
    for (ty, base, from, to) in [
        (I8, loaded, CallLayout::WRAPS_THIS, CallLayout::CALLEE_WRAPS_THIS),
        (I16, prepared, CallLayout::REGISTERS, CallLayout::CALLEE_REGISTERS),
        (I16, prepared, CallLayout::PARAMS, CallLayout::CALLEE_PARAMS),
    ] {
        let it = b.ins().load(ty, trusted, base, offset(from));
        b.ins().store(trusted, it, entry, offset(to));
    }
    let func = b.ins().uload32(trusted, call, offset(Layout::FAST_CLOSURE + Layout::CLOSURE_FUNC));
    for (it, to) in [(func, CallLayout::CALLEE_FUNC), (direct, CallLayout::CALLEE_DIRECT), (prepared, CallLayout::CALLEE_DATA), (code, CallLayout::CALLEE_CODE)] {
        b.ins().store(trusted, it, entry, offset(to));
    }
    b.ins().jump(found, &[]);
    b.switch_to_block(found);
    let wraps = b.ins().load(I8, trusted, entry, offset(CallLayout::CALLEE_WRAPS_THIS));
    let (this, fine) = (b.create_block(), b.create_block());
    b.ins().brif(wraps, this, &[], fine, &[]);
    b.switch_to_block(this);
    let receiver = b.ins().load(I64, trusted, window, 8);
    let kind = b.ins().ushr_imm_u(receiver, i64::from(ValueBits::TAG_SHIFT));
    let is = b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::OBJECT).cast_signed());
    b.ins().brif(is, fine, &[], other, &[]);
    b.switch_to_block(fine);
    // Whether there is room for its registers, its frame and it, and time left.
    let registers = b.ins().uload16(I64, trusted, entry, offset(CallLayout::CALLEE_REGISTERS));
    let bytes = b.ins().ishl_imm_u(registers, 3);
    let top = b.ins().iadd(window, bytes);
    let next = has_room(b, ctx, top, other);
    let two = b.ins().load(I64X2, trusted, entry, offset(CallLayout::CALLEE_CODE));
    b.ins().store(trusted, two, next, offset(CallLayout::LOADED));
    let none = b.ins().iconst(I64, i64::try_from(CallLayout::NO_HEADER).expect("half of all there are"));
    let [pc, win, given, ret] = [pc, win, argc, ret].map(|n| b.ins().uextend(I64, n));
    let note = b.ins().ishl_imm_u(pc, CallLayout::NOTE_OVER_SHIFT);
    let note = b.ins().bor_imm_s(note, CallLayout::NOTE_OVER);
    for (it, at) in [(none, CallLayout::SIDE), (given, CallLayout::ARGC), (registers, CallLayout::COUNT), (ret, CallLayout::RET), (win, CallLayout::BASE), (note, CallLayout::NOTE)] {
        b.ins().store(trusted, it, next, offset(at));
    }
    b.ins().store(trusted, next, ctx, offset(MachineCtx::FRAME));
    // Without a context no function is known.
    let none = b.ins().iconst(I64, -1);
    let function = b.ins().select(context, word, none);
    let context = b.ins().bxor_imm_s(context, (tag(ValueTag::CONTEXT) << ValueBits::TAG_SHIFT).cast_signed());
    for (it, to) in [(function, InContext::FUNCTION), (context, InContext::CONTEXT)] {
        b.ins().store(trusted, it, ctx, offset(MachineCtx::KNOWN + to));
    }
    let (direct, prepared) = (b.ins().load(I64, trusted, entry, offset(CallLayout::CALLEE_DIRECT)), b.ins().load(I64, trusted, entry, offset(CallLayout::CALLEE_DATA)));
    let params = b.ins().uload16(I32, trusted, entry, offset(CallLayout::CALLEE_PARAMS));
    let fewer = b.ins().icmp(IntCC::UnsignedLessThan, argc, params);
    let few = b.ins().bor_imm_s(argc, i64::from(Machine::FEW.cast_signed()));
    let called = b.ins().iconst(I32, i64::from(Machine::CALLED));
    let number = b.ins().select(fewer, few, called);
    let entry = b.import_signature(self::entry());
    b.ins().return_call_indirect(entry, direct, &[ctx, number, prepared]);
}

/// Builds a function of these parameters that `body` gives the instructions of.
fn plain(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, target: TargetFrontendConfig, convention: CallConv, params: &[Type], body: impl FnOnce(&mut FunctionBuilder<'_>, &[Value])) {
    func.signature = Signature::new(convention);
    func.signature.params.extend(params.iter().map(|&ty| AbiParam::new(ty)));
    let mut b = FunctionBuilder::new(func, frontend);
    let first = b.create_block();
    b.append_block_params_for_function_params(first);
    b.switch_to_block(first);
    let params = b.block_params(first).to_vec();
    body(&mut b, &params);
    b.ins().return_(&[]);
    b.seal_all_blocks();
    b.finalize(target);
}

/// What enters machine code from elsewhere: it takes the context, the window, the number of the entry, the function's data and the address,
/// and calls that. The result is then at [`MachineCtx::CAME`], if the function returned.
pub fn launch(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    plain(func, frontend, target, convention, &[I64, I64, I32, I64, I64], |b, params| {
        let &[ctx, window, number, prepared, code] = params else { unreachable!("its five parameters") };
        let entry = b.import_signature(entry());
        // Whoever calls this wants the register back as it was.
        let before = b.ins().get_pinned_reg(I64);
        b.ins().set_pinned_reg(window);
        let call = b.ins().call_indirect(entry, code, &[ctx, number, prepared]);
        let result = b.inst_results(call)[1];
        b.ins().store(MemFlagsData::trusted(), result, ctx, offset(MachineCtx::CAME));
        b.ins().set_pinned_reg(before);
    });
}

const CAREFUL: [Type; 4] = [I64; 4];

/// What [`MachineCtx::CAREFUL`] is: it takes the address of the function and what to give that, first the context.
pub fn careful(func: &mut ir::Function, frontend: &mut FunctionBuilderContext, convention: CallConv, target: TargetFrontendConfig) {
    plain(func, frontend, target, CallConv::PreserveAll, &CAREFUL, |b, params| {
        let &[to, ctx, x, y] = params else { unreachable!("its four parameters") };
        let mut any = Signature::new(convention);
        any.params.extend(CAREFUL[1..].iter().map(|&ty| AbiParam::new(ty)));
        any.returns.push(AbiParam::new(I64));
        let any = b.import_signature(any);
        let call = b.ins().call_indirect(any, to, &[ctx, x, y]);
        let came = b.inst_results(call)[0];
        b.ins().store(MemFlagsData::trusted(), came, ctx, i32::try_from(MachineCtx::CAME).expect("offsets are small"));
    });
}

fn step(convention: CallConv) -> Signature {
    let mut s = Signature::new(convention);
    s.params = vec![AbiParam::new(I64), AbiParam::new(I32)];
    s.returns = vec![AbiParam::new(I32)];
    s
}

fn same_text(convention: CallConv) -> Signature {
    let mut s = Signature::new(convention);
    s.params = vec![AbiParam::new(I64), AbiParam::new(I64)];
    s.returns = vec![AbiParam::new(I32)];
    s
}

/// What works out a function of `Math`.
fn work(convention: CallConv) -> Signature {
    let mut s = Signature::new(convention);
    s.params = vec![AbiParam::new(F64); 3];
    s.returns = vec![AbiParam::new(F64)];
    s
}

/// [`Layout::CELL`] as a shift.
const CELL: i64 = Layout::CELL.trailing_zeros() as i64;
const _: () = assert!(Layout::CELL.is_power_of_two());

/// Where a merged function returns to, among the instructions that control goes to.
const RETURNED: usize = usize::MAX;

/// A number that is an integer.
#[derive(Clone, Copy)]
enum Whole {
    /// This one, of 32 bits.
    Int(Value),
    /// One for which there is this fact, a [`Fact::Small`] or a [`Fact::Count`].
    Of(Fact),
}

/// What is known of a register.
#[derive(Clone, Copy, Default)]
struct Known {
    word: Option<Value>,
    /// The word as a number.
    float: Option<Value>,
    /// The number as an integer of 32 bits, which it is.
    int: Option<Value>,
    /// The low 32 bits of the number, and whether it is an integer.
    low: Option<(Value, Value)>,
    /// The number as an integer of 64 bits, of a [`Fact::Whole`].
    wide: Option<Value>,
    /// The boolean, 0 or 1.
    truth: Option<Value>,
    /// The upper bits of the word.
    tag: Option<u64>,
    number: bool,
    /// The whole word.
    constant: Option<u64>,
}

impl Known {
    fn constant(bits: u64) -> Self {
        let number = bits < ValueBits::BOXED_MIN;
        Self { constant: Some(bits), number, tag: (!number).then_some(bits >> ValueBits::TAG_SHIFT), ..Self::default() }
    }

    /// What is so in both cases.
    fn meet(self, other: Self) -> Self {
        fn same<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<T> {
            if a == b { a } else { None }
        }
        Self {
            word: same(self.word, other.word),
            float: same(self.float, other.float),
            int: same(self.int, other.int),
            low: same(self.low, other.low),
            wide: same(self.wide, other.wide),
            truth: same(self.truth, other.truth),
            tag: same(self.tag, other.tag),
            number: self.number && other.number,
            constant: same(self.constant, other.constant),
        }
    }
}

/// What an element of an array is looked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Read,
    /// As [`Self::Read`], but not if the element is between gaps.
    ReadWhole,
    /// Not if it is between gaps, or cannot be changed.
    Write,
}

/// What is known of an object, by the word for it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    /// Its properties are where those of an ordinary one are. No object stops being that.
    plain: bool,
    /// Its shape, until something runs that is not known here.
    shape: Option<usize>,
    /// Of an array: where its first elements are, and how many of them are there. That is so for as long as the shape.
    list: Option<(Value, Value)>,
    /// Of an array: its elements can be changed. That is so for as long as its first ones are where they are.
    open: bool,
    /// Where it is, which is only something else than its word.
    address: Option<Value>,
    /// Where its properties are that are not in it, if its shape tells that they are in one piece. That is so for as long as the shape.
    store: Option<Value>,
    /// Where its shape is, and how many properties that has at least. That is so for as long as the shape.
    marks: Option<(Value, usize)>,
}

/// The object and the name of the property that the last [`Op::ForInNext`] found, and the address of the cell with it. That is 0 as soon as anything came since
/// that may have changed it, on whichever way, and where the interpreter goes on here.
#[derive(Clone, Copy)]
struct Named {
    object: Variable,
    name: Variable,
    place: Variable,
}

impl Named {
    /// Whether `op` runs no script and changes no object, but where [`Script::unname`] says so: what it may leave to the interpreter does.
    fn outlasts(op: Op) -> bool {
        matches!(
            op,
            Op::ForInNext
                | Op::GetKeyed
                | Op::Mov
                | Op::LoadHole
                | Op::LoadUndefined
                | Op::LoadInt
                | Op::LoadTrue
                | Op::LoadFalse
                | Op::LoadNull
                | Op::LoadGlobal
                | Op::LoadContext
                | Op::ContextOf
                | Op::LogicalNot
                | Op::Jump
                | Op::JumpIfTrue
                | Op::JumpIfFalse
                | Op::JumpIfUndefined
                | Op::JumpIfNotUndefined
        )
    }
}

/// What is known at one place. All values in it are there wherever control can be then.
#[derive(Clone, Default)]
struct State {
    known: HashMap<usize, Known>,
    seen: HashMap<Value, Seen>,
    /// Whether what is kept in [`Reaches`] is up to date.
    current: bool,
    /// Whether [`Named`] may say something on one of the ways to here.
    named: bool,
}

impl State {
    /// Keeps what is so in `other` too.
    fn meet(&mut self, other: &Self) {
        self.known.retain(|r, known| {
            let Some(&other) = other.known.get(r) else { return false };
            *known = known.meet(other);
            true
        });
        self.seen.retain(|word, seen| {
            let Some(other) = other.seen.get(word) else { return false };
            seen.plain &= other.plain;
            seen.shape = seen.shape.filter(|_| seen.shape == other.shape);
            seen.list = seen.list.filter(|_| seen.list == other.list);
            seen.open &= other.open;
            seen.address = seen.address.filter(|_| seen.address == other.address);
            seen.store = seen.store.filter(|_| seen.store == other.store);
            seen.marks = seen.marks.filter(|_| seen.marks == other.marks);
            true
        });
        self.current &= other.current;
        self.named |= other.named;
    }
}

/// Registers that hold the same as another, by what was last copied to them, or where from an object or context they were read.
///
/// It only decides what shares a variable, so it may be wrong: what is in that is compared with what is looked for.
#[derive(Default)]
struct Copies(HashMap<usize, usize>);

impl Copies {
    /// Stands for what is at `place` in what register `r` holds. No register has a number like this.
    fn read(&self, r: usize, place: usize) -> usize {
        const PRIME: usize = 1_000_003;
        1 << 32 | (self.of(r).wrapping_mul(PRIME) ^ place).wrapping_mul(PRIME) & 0xFFFF_FFFF
    }

    fn of(&self, r: usize) -> usize {
        self.0.get(&r).copied().unwrap_or(r)
    }

    /// Goes past an instruction.
    fn pass(&mut self, op: Op, w: Insn) {
        let writes = Writes::of(op, w);
        let from = match op {
            Op::Mov => Some(self.of(usize::from(w.a()))),
            // The arrays of a loop are often in an object or outside of the function, and come by way of the same few registers.
            Op::GetNamed | Op::LoadContext => Some(self.read(usize::from(w.a()), usize::from(w.b()))),
            _ => None,
        };
        if let Some(from) = from {
            let d = usize::from(w.d());
            if from != d {
                self.0.retain(|&copy, &mut of| copy != d && of != d);
                self.0.insert(d, from);
            }
        } else if writes != Writes::None && !self.0.is_empty() {
            self.0.retain(|&copy, &mut of| !writes.to(copy) && !writes.to(of));
        }
    }
}

const fn tag(t: u8) -> u64 {
    0xFFF1 + t as u64
}

const _: () = assert!(tag(ValueTag::UNDEFINED) == ValueBits::UNDEFINED >> ValueBits::TAG_SHIFT && tag(ValueTag::BOOL) == ValueBits::TRUE >> ValueBits::TAG_SHIFT);

/// Where the code of a function can be entered and what jumps where.
struct Shape {
    // Sanderling: use FxHash collections for O(1) lookup tables; keep `entries` in `BTreeSet`
    // because `Machine::new` and shelf persistence require ascending entry order.
    starts: HashSet<usize>,
    entries: BTreeSet<usize>,
    /// The starts where control also comes from elsewhere than from instructions before them.
    fresh: HashSet<usize>,
    /// What is true of the registers at the starts.
    facts: HashMap<usize, Facts>,
    /// The registers that are of no use there.
    unused: HashMap<usize, Vec<usize>>,
    /// Sanderling: sorted PCs of call/construct instructions matching `ExecutionData`'s portable `Direct` table.
    directs: Vec<u32>,
    /// Whether anything is run more than once.
    loops: bool,
}

impl Shape {
    fn at(pc: usize, off: i64) -> Option<usize> {
        usize::try_from(i64::try_from(pc).ok()?.checked_add(off)?).ok()
    }

    fn target(pc: usize, w: Insn, op: Op) -> Option<usize> {
        match op {
            Op::JumpLong => Self::at(pc, i64::from(w.imm32().cast_signed())),
            _ if op.spec().fmt() == Fmt::B && op.spec().args()[2] == Arg::Off => Self::at(pc, i64::from(w.off())),
            _ => None,
        }
    }

    /// Whether the next instruction to run after `op` may be in another frame, and then the one after it.
    fn calls(op: Op) -> bool {
        matches!(op, Op::Call | Op::CallNamed | Op::CallGlobal | Op::CallSpread | Op::CallSpreadAmid | Op::CallArguments | Op::ApplyArguments | Op::Construct | Op::ConstructSpread | Op::ConstructArguments | Op::ConstructForward | Op::CallJsRuntime | Op::SuspendGenerator)
    }

    /// `apart` says whether the code is that of a function of its own, not of one merged into another.
    fn new(source: &Source, apart: bool) -> Option<Self> {
        let insns = &source.code.insns;
        let (mut starts, mut entries, mut jumps, mut directs) = (HashSet::default(), BTreeSet::from([0]), HashMap::<usize, Vec<usize>>::default(), Vec::new());
        let mut loops = false;
        for (pc, &w) in insns.iter().enumerate() {
            let op = w.op()?;
            if !MachineJob::has_step(op) {
                return None;
            }
            if matches!(op, Op::Call | Op::CallNamed | Op::CallGlobal | Op::Construct) {
                directs.push(u32::try_from(pc).ok()?);
            }
            if let Some(t) = Self::target(pc, w, op) {
                starts.insert(t);
                jumps.entry(pc).or_default().push(t);
                if t <= pc {
                    entries.insert(t);
                    loops = true;
                }
            }
            if op == Op::JumpTable
                && let Some(Constant::JumpTable(cases)) = source.code.constants.get(usize::from(w.b()))
            {
                for &o in cases.iter().filter(|&&o| o != u32::MAX) {
                    let t = Self::at(pc, i64::from(o))?;
                    starts.insert(t);
                    jumps.entry(pc).or_default().push(t);
                }
            }
            if op == Op::SuspendGenerator && apart {
                // Whoever resumes the function does the instruction after this one, which takes the registers back.
                entries.insert(pc + 2);
            } else if Self::calls(op) && Script::of_math(source, pc, w).is_none() || matches!(op, Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy) && matches!(source.hint(pc), Hint::Accessor { .. }) || Script::of_proxies(source, pc, op) {
                if apart {
                    entries.insert(pc + 1);
                } else {
                    starts.insert(pc + 1);
                }
            }
        }
        entries.extend(source.code.handlers.iter().map(|h| h.handler as usize));
        entries.remove(&insns.len());
        starts.extend(&entries);
        let fresh: HashSet<usize> = entries.iter().copied().collect();
        // The interpreter goes on there by itself.
        entries.retain(|&pc| pc == 0 || !source.is_unrun(pc));
        if starts.is_empty() || starts.iter().any(|&t| t >= insns.len()) {
            return None;
        }
        let roots = source.code.handlers.iter().map(|h| h.handler as usize).chain([0]);
        let facts = Facts::at_starts(source, &starts, &jumps, roots);
        let unused = crate::facts::unused(source, &starts, &jumps);
        Some(Self { starts, entries, fresh, facts, unused, directs, loops })
    }
}

/// A function of the job's that gets merged into it.
#[derive(Clone, Copy)]
pub struct Merged<'a> {
    pub called: &'a Called,
    /// The function that calls it (0 for the outer function, else 1 + place among `callees`), and its own number of that kind.
    by: u32,
    number: u32,
    /// How many of these before this one its caller is, or 0.
    pub up: u32,
}

/// The functions among the job's that get merged into it.
pub fn merged(job: &MachineJob) -> Vec<Merged<'_>> {
    /// The most instructions of all together: those that are called from the function itself, and all.
    const MOST: [usize; 2] = [600, 800];
    /// One with no more than these is hardly longer than a call, so it counts for a quarter.
    const TINY: usize = 12;
    let mut used = 0;
    // By the place among all, that among those which are merged.
    let mut places: Vec<Option<usize>> = Vec::new();
    let mut merged: Vec<Merged<'_>> = Vec::new();
    for (called, number) in job.callees.iter().zip(1..) {
        let by = called.by.map(|by| places[by]);
        let own = called.source.code.insns.len();
        let length = used + if own <= TINY { own.div_ceil(4) } else { own };
        let fits = by != Some(None) && length <= MOST[usize::from(by.is_some())] && Inner::takes(&called.source);
        places.push(fits.then_some(merged.len()));
        if fits {
            used = length;
            let up = by.flatten().map_or(0, |by| merged.len() - by);
            let by = called.by.and_then(|by| u32::try_from(by + 1).ok()).unwrap_or(0);
            merged.push(Merged { called, by, number, up: u32::try_from(up).unwrap_or(0) });
        }
    }
    merged
}

/// A function whose instructions run on the window of a call, without a frame. That is only there while something runs that may look for it, or call
/// others; and the first instruction that is not as expected has the interpreter go on with one. Nothing here is run twice, and what is in the registers
/// is the same either way.
#[derive(Clone, Copy)]
struct Inner {
    /// The window, a register of the function that has the frame, and the number of the [`Site`].
    win: usize,
    site: usize,
    /// How many merged functions it is in, with itself.
    depth: usize,
    /// The callee's caches and strings.
    ics: Value,
    strings: Value,
    /// The callee's data.
    data: Value,
    /// The closure that is called.
    closure: Value,
    /// The register that the result goes to, as `win`.
    ret: usize,
    /// It fills the object in its second register, which is the result unless it returns another.
    construct: bool,
    /// Where its registers end, as `win`.
    top: usize,
    /// Where a return goes.
    end: Block,
    /// Goes on with a frame, from the instruction it is given.
    apart: Block,
}

impl Inner {
    /// Whether the instructions of `source` are likely to need no interpreter, or only one at a time.
    fn takes(source: &Source) -> bool {
        if source.guesses() {
            return source.code.handlers.is_empty() && source.code.insns.iter().all(|w| w.op().is_some_and(Self::is_for));
        }
        source.code.handlers.is_empty()
            && source.code.insns.iter().enumerate().filter(|&(pc, _)| !source.is_unrun(pc)).all(|(pc, &w)| {
                let Some(op) = w.op() else { return false };
                match op {
                    _ if Script::of_proxies(source, pc, op) => false,
                    Op::GetNamed => match source.hint(pc) {
                        Hint::Accessor { .. } | Hint::Length | Hint::Reads => false,
                        Hint::Given { above, .. } => above <= ABOVE,
                        // It did not run, reads a length, or finds many things. That shows when it is left too often.
                        _ => true,
                    },
                    Op::SetNamed | Op::SetNamedSloppy => Layout::PLAIN_WRITES && matches!(source.hint(pc), Hint::Found { above: 0, .. } | Hint::Adds { depth: 0..=ABOVE, .. } | Hint::None),
                    Op::SetKeyed | Op::SetKeyedSloppy | Op::StoreContext => Layout::PLAIN_WRITES,
                    Op::LoadConst => matches!(source.code.constants.get(w.imm32() as usize), Some(Constant::Number(_) | Constant::String(_) | Constant::Utf16(_))),
                    Op::GetKeyed | Op::ContextOf | Op::ContextUp | Op::LoadContext | Op::TypeOf | Op::LooseEq | Op::ToBoolean | Op::LogicalNot | Op::CheckHole => true,
                    Op::Call | Op::CallNamed if Script::is_char_code(source, pc, w) || Script::of_math(source, pc, w).is_some() => true,
                    Op::LoadGlobal => source.is_plain_global(pc),
                    Op::StoreGlobal | Op::StoreGlobalSloppy => Layout::PLAIN_WRITES && source.is_plain_global(pc),
                    Op::Call | Op::CallNamed | Op::CallGlobal | Op::Construct => u32::try_from(pc).is_ok_and(|pc| source.idle.contains(&pc)),
                    // These end in an error.
                    Op::Return | Op::Throw | Op::Unreachable => true,
                    Op::JumpLoop | Op::LoopInc | Op::JumpTable | Op::Exp | Op::TestTypeOf | Op::CheckSuperCalled => false,
                    Op::LoadGlobalTypeof | Op::LoadModule | Op::StoreModule => false,
                    Op::NewClosure | Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty => false,
                    Op::DefineNamed | Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral => false,
                    Op::In | Op::InstanceOf | Op::ToName | Op::ToObject | Op::DeleteStrict | Op::DeleteSloppy => false,
                    Op::ForInEnumerate | Op::ForInPrepare | Op::ForInNext | Op::JumpIfForInDone => false,
                    _ => !matches!(Writes::of(op, w), Writes::Any | Writes::Call(..) | Writes::Step(..)),
                }
            })
    }

    /// Whether a merged function may have such an instruction.
    fn is_for(op: Op) -> bool {
        match op {
            Op::JumpLoop | Op::LoopInc | Op::GeneratorSwitch | Op::SuspendGenerator | Op::ResumeGenerator => false,
            Op::LoadNewTarget | Op::NewMappedArguments | Op::NewUnmappedArguments | Op::NewRestParameter => false,
            Op::ArgumentsLength | Op::ArgumentsAt | Op::CallArguments | Op::ApplyArguments => false,
            Op::CheckSuperCalled | Op::CheckSuperNotCalled | Op::CheckSuperConstructor | Op::FindConstructor => false,
            Op::ConstructSpread | Op::ConstructArguments | Op::ConstructForward | Op::CallJsRuntime | Op::StoreModule => false,
            _ => true,
        }
    }
}

pub struct Script<'a> {
    b: FunctionBuilder<'a>,
    /// The function whose instructions come next.
    source: &'a Source,
    /// Which one that is (0 for the outer function, else 1 + place among `callees`).
    which: u32,
    /// The calls to make without a frame, by the function and the instruction, with the number of the site.
    merged: HashMap<(u32, usize), Vec<(usize, Merged<'a>)>>,
    /// What there is of the function that is being merged into another.
    inner: Option<Inner>,
    /// The merged functions that it is in, the outermost first.
    outer: Vec<Inner>,
    /// What says for which objects the functions that this one is merged into know views and which global variables they know, as [`Self::forget_views`] forgets
    /// it.
    above: Vec<Variable>,
    /// Whether merged functions may open their frames for a while, and whether one did.
    frames: bool,
    opened: bool,
    /// Whether those of the merged functions are open.
    framed: bool,
    /// Whether what [`Self::find`] finds may also be an accessor or [`Reaches::NOTHING`], as it is compared with a function next.
    raw: bool,
    /// What the code says of itself, for [`crate::sink`].
    marks: Marks,
    /// Where to go on if what is about to be called is one of these, which nobody looked at yet.
    unsure: Option<Block>,
    /// Blocks that go on apart: where that is, and with which instruction.
    after: Vec<(Block, Block, usize)>,
    /// See [`Self::leaving`]: for instructions that call nothing, and for the others.
    leaves: [Option<Block>; 2],
    shape: Shape,
    target: TargetFrontendConfig,
    at: HashMap<usize, Block>,
    known: HashMap<usize, Known>,
    /// Numbers that are integers, and what they are made from, where that is not to be seen in the instructions.
    whole: HashMap<Value, Whole>,
    /// The sums and differences of an integer that [`Self::exact`] knows, the first, and a value it does not know, and whether that is subtracted.
    sums: HashMap<Value, (Value, Value, bool)>,
    /// See [`State`].
    seen: HashMap<Value, Seen>,
    current: bool,
    /// The address of the function's [`Reaches`].
    reaches: usize,
    places: usize,
    changes: usize,
    /// What is known where control goes to an instruction further on, and by [`RETURNED`] where it leaves a merged function.
    arrived: HashMap<usize, State>,
    /// What is true before the instruction at hand.
    facts: Facts,
    copies: Copies,
    /// By register and kind, a typed array that was there, or [`NO_VALUE`], and where it was found among [`Views`]. With the kind [`LENGTH`] it is known
    /// that its `length` is what the view says.
    views: HashMap<(usize, u8), [Variable; 2]>,
    /// By the place of its name among the constants, a global variable, or [`NO_VALUE`] if it is to be looked for.
    globals: HashMap<usize, Variable>,
    /// How many instructions ran in loops that are not taken off what is granted yet.
    turns: Variable,
    /// If one of the functions has such a loop.
    names: Option<Named>,
    /// See [`State::named`].
    named: bool,
    ctx: Value,
    /// The function's data, and the addresses of its caches and strings.
    prepared: Value,
    ics: Value,
    strings: Value,
    /// The address of the registers, for the instruction at hand.
    window: Value,
    /// How many registers the function has.
    registers: usize,
    step: SigRef,
    same_text: SigRef,
    work: SigRef,
    next: SigRef,
    caller: SigRef,
    seeker: SigRef,
    /// Of what [`MachineCtx::CAREFUL`] is.
    careful: SigRef,
    find: SigRef,
    /// Of the [`Helpers::ANSWERS`].
    answer: SigRef,
    import: SigRef,
    leave: SigRef,
    /// Has all callers leave the machine code.
    exit: Block,
    /// Has the interpreter go on at the instruction it is given.
    stray: Block,
    /// Returns: given the instruction, the register that is returned and what is in it.
    done: Block,
    /// The instruction at hand.
    pc: usize,
}

impl<'a> Script<'a> {
    /// How many instructions are looked at at most to see that a number is an integer.
    const STEPS: usize = 24;

    pub fn new(func: &'a mut ir::Function, frontend: &'a mut FunctionBuilderContext, job: &'a MachineJob, convention: CallConv, target: TargetFrontendConfig) -> Option<Self> {
        let source = &job.source;
        if source.code.insns.len() > MOST {
            return None;
        }
        let shape = Shape::new(source, true)?;
        func.signature = entry();
        let mut b = FunctionBuilder::new(func, frontend);
        let first = b.create_block();
        b.append_block_params_for_function_params(first);
        b.switch_to_block(first);
        let ctx = b.block_params(first)[0];
        let prepared = b.block_params(first)[2];
        let window = b.ins().get_pinned_reg(I64);
        let [ics, strings] = [CallLayout::ICS, CallLayout::STRINGS].map(|from| b.ins().load(I64, MemFlagsData::trusted(), prepared, offset(from)));
        let at = shape.starts.iter().map(|&pc| (pc, b.create_block())).collect();
        let step = b.import_signature(step(convention));
        let same_text = b.import_signature(self::same_text(convention));
        let work = b.import_signature(self::work(convention));
        let mut import = self::step(convention);
        import.returns = vec![AbiParam::new(I64)];
        let import = b.import_signature(import);
        let mut find = self::step(convention);
        find.params.push(AbiParam::new(I64));
        find.returns = vec![AbiParam::new(I64)];
        let mut next = find.clone();
        next.params.push(AbiParam::new(I64));
        let next = b.import_signature(next);
        let find = b.import_signature(find);
        let mut answer = Signature::new(convention);
        answer.params.extend([I64; 3].map(AbiParam::new));
        answer.returns = vec![AbiParam::new(I64)];
        let answer = b.import_signature(answer);
        let mut wide = self::step(convention);
        wide.params.push(AbiParam::new(I32));
        wide.returns = vec![AbiParam::new(I64)];
        let leave = b.import_signature(wide);
        let caller = b.import_signature(self::caller());
        let seeker = b.import_signature(self::seeker());
        let mut careful = Signature::new(CallConv::PreserveAll);
        careful.params.extend(CAREFUL.map(AbiParam::new));
        let careful = b.import_signature(careful);
        let (exit, done, stray) = (b.create_block(), b.create_block(), b.create_block());
        b.append_block_param(stray, I32);
        b.set_cold_block(stray);
        for ty in [I32, I64] {
            b.append_block_param(done, ty);
        }
        b.set_cold_block(exit);
        let (mut views, mut globals) = (HashMap::default(), HashMap::default());
        let mut copies = Copies::default();
        for (pc, &w) in source.code.insns.iter().enumerate().filter(|_| shape.loops) {
            if shape.starts.contains(&pc) {
                copies.0.clear();
            }
            let Some(op) = w.op() else { continue };
            if let (Op::GetKeyed | Op::SetKeyed | Op::SetKeyedSloppy, Some(kind)) = (op, source.kind(pc))
                && Self::numbers(kind)
                && views.len() < VIEWS
            {
                views.entry((copies.of(usize::from(w.a())), kind as u8)).or_insert_with(|| [b.declare_var(I64), b.declare_var(I64)]);
            }
            if op == Op::GetNamed && source.hint(pc) == Hint::Length && Self::is_length(source, usize::from(w.b())) && views.len() < VIEWS {
                views.entry((copies.of(usize::from(w.a())), LENGTH)).or_insert_with(|| [b.declare_var(I64), b.declare_var(I64)]);
            }
            if op == Op::LoadGlobal && globals.len() < GLOBALS {
                globals.entry(w.imm32() as usize).or_insert_with(|| b.declare_var(I64));
            }
            copies.pass(op, w);
        }
        if !views.is_empty() || !globals.is_empty() {
            let none = b.ins().iconst(I64, NO_VALUE);
            for &var in views.values().flatten().chain(globals.values()) {
                b.def_var(var, none);
            }
        }
        let turns = b.declare_var(I64);
        let zero = b.ins().iconst(I64, 0);
        b.def_var(turns, zero);
        let loops = |code: &Source| code.code.insns.iter().any(|w| w.op() == Some(Op::ForInNext));
        let callees = merged(job);
        let names = (loops(source) || callees.iter().any(|merged| loops(&merged.called.source))).then(|| {
            let [object, name, place] = [(); 3].map(|()| {
                let var = b.declare_var(I64);
                b.def_var(var, zero);
                var
            });
            Named { object, name, place }
        });
        let facts = Facts::of_none();
        let mut by_call = HashMap::<_, Vec<_>>::default();
        for (merged, site) in callees.into_iter().zip(job.sites..) {
            by_call.entry((merged.by, merged.called.pc as usize)).or_default().push((site, merged));
        }
        Some(Self {
            b,
            source,
            which: 0,
            merged: by_call,
            inner: None,
            outer: Vec::new(),
            above: Vec::new(),
            frames: source.guesses(),
            opened: false,
            framed: false,
            raw: false,
            marks: Marks::default(),
            unsure: None,
            after: Vec::new(),
            leaves: [None; 2],
            shape,
            target,
            at,
            known: HashMap::default(),
            whole: HashMap::default(),
            sums: HashMap::default(),
            seen: HashMap::default(),
            current: false,
            reaches: job.reaches,
            places: job.places,
            changes: job.changes,
            arrived: HashMap::default(),
            facts,
            copies: Copies::default(),
            views,
            globals,
            turns,
            names,
            named: false,
            ctx,
            prepared,
            ics,
            strings,
            window,
            registers: usize::from(source.code.registers).max(2 + usize::from(source.code.params)),
            step,
            same_text,
            work,
            next,
            caller,
            seeker,
            careful,
            find,
            answer,
            import,
            leave,
            exit,
            stray,
            done,
            pc: 0,
        })
    }

    /// The instructions the code can be entered at.
    pub fn run(mut self) -> Option<(Box<[u32]>, Marks)> {
        let which = self.b.block_params(self.b.current_block()?)[1];
        let entries: Vec<usize> = self.shape.entries.iter().copied().collect();
        let (called, others) = (self.block(), self.cold());
        const { assert!(Machine::CALLED == 0) };
        self.b.ins().brif(which, others, &[], called, &[]);
        self.b.switch_to_block(others);
        self.missing(which, called)?;
        let blocks: Vec<_> = [self.exit].into_iter().chain(entries.iter().map(|pc| self.at[pc])).collect();
        self.table(which, &blocks, self.exit);
        self.b.switch_to_block(called);
        self.begin()?;
        self.marks.start = self.b.func.dfg.num_insts();
        self.body()?;
        self.leaving();
        self.finish();
        self.b.switch_to_block(self.stray);
        let pc = self.b.block_params(self.stray)[0];
        let helper = self.helper(Helpers::STRAY);
        self.native(self.step, helper, pc, None);
        self.b.ins().jump(self.exit, &[]);
        self.b.switch_to_block(self.exit);
        let leave = self.b.ins().iconst(I32, i64::from(MachineCtx::LEAVE));
        let nothing = self.bits(ValueBits::UNDEFINED);
        self.b.ins().return_(&[leave, nothing]);
        self.b.seal_all_blocks();
        self.b.finalize(self.target);
        Some((entries.into_iter().map(|pc| u32::try_from(pc).ok()).collect::<Option<_>>()?, self.marks))
    }

    /// Fills the registers of the function, which was just called: all but the first two and the parameters it was given.
    fn begin(&mut self) -> Option<()> {
        let code = &self.source.code;
        let params = 2 + usize::from(code.params);
        let registers = usize::from(code.registers).max(params);
        self.fill(params, registers);
        let start = *self.at.get(&0)?;
        self.b.ins().jump(start, &[]);
        Some(())
    }

    /// Goes to `called` if the function was called with fewer arguments than it has parameters, once the others are there.
    fn missing(&mut self, which: Value, called: Block) -> Option<()> {
        let params = 2 + usize::from(self.source.code.params);
        if params == 2 {
            return Some(());
        }
        let (fill, entry) = (self.cold(), self.cold());
        let few = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, which, 0);
        self.b.ins().brif(few, fill, &[], entry, &[]);
        self.b.switch_to_block(fill);
        // From the first that is missing on.
        let missing: Vec<_> = (2..params).map(|r| (r, self.cold())).collect();
        let given = self.b.ins().band_imm_s(which, i64::from(!Machine::FEW));
        self.table(given, &missing.iter().map(|&(_, block)| block).collect::<Vec<_>>(), called);
        let undefined = i64::try_from(ValueBits::UNDEFINED.cast_signed()).ok()?;
        for (i, &(r, block)) in missing.iter().enumerate() {
            self.b.switch_to_block(block);
            let undefined = self.b.ins().iconst(I64, undefined);
            self.store(undefined, self.window, r * 8);
            self.b.ins().jump(missing.get(i + 1).map_or(called, |next| next.1), &[]);
        }
        self.b.switch_to_block(entry);
        Some(())
    }

    /// Has `undefined` in the registers from the first to before the last: two at a time, as each would have the constant with it.
    fn fill(&mut self, from: usize, to: usize) {
        let undefined = self.bits(ValueBits::UNDEFINED);
        if to > from + 1 {
            let two = [ValueBits::UNDEFINED.to_le_bytes(); 2].concat();
            let two = self.b.func.dfg.constants.insert(two.into());
            let two = self.b.ins().vconst(I64X2, two);
            for r in (from..to - 1).step_by(2) {
                self.store(two, self.window, r * 8);
            }
        }
        if to > from {
            self.store(undefined, self.window, (to - 1) * 8);
        }
    }

    /// Closes the frame, for all returns of the function.
    fn finish(&mut self) {
        self.b.switch_to_block(self.done);
        let &[pc, word] = self.b.block_params(self.done) else { unreachable!("its two parameters") };
        let slow = self.cold();
        let frame = self.of_context(I64, MachineCtx::FRAME);
        let note = self.load(I64, frame, CallLayout::NOTE);
        let plain = self.b.ins().icmp_imm_s(IntCC::NotEqual, note, CallLayout::NOTE_SLOW);
        self.need(plain, slow);
        let below = self.b.ins().iadd_imm_s(frame, -i64::from(offset(CallLayout::FRAME)));
        self.store(below, self.ctx, MachineCtx::FRAME);
        let next = self.b.ins().iconst(I32, i64::from(MachineCtx::NEXT));
        self.marks.done = self.b.current_block();
        self.b.ins().return_(&[next, word]);
        self.b.switch_to_block(slow);
        let helper = self.helper(Helpers::LEAVE);
        let call = self.b.ins().call_indirect(self.leave, helper, &[self.ctx, pc, pc]);
        let status = self.b.inst_results(call)[0];
        let status = self.b.ins().ireduce(I32, status);
        let word = self.of_context(I64, MachineCtx::CAME);
        self.b.ins().return_(&[status, word]);
    }

    /// All instructions of `self.source`.
    fn body(&mut self) -> Option<()> {
        let mut open = false;
        for pc in 0..self.source.code.insns.len() {
            self.pc = pc;
            if let Some(&block) = self.at.get(&pc) {
                if open {
                    self.goto(pc)?;
                }
                self.b.switch_to_block(block);
                // Not those of a merged function: what a collection meets there before the first write is left from an earlier call, and has not been
                // looked after since.
                if self.inner.is_none()
                    && let Some(unused) = self.shape.unused.get(&pc)
                {
                    self.marks.unused.push((block, unused.iter().map(|r| offset(r * 8)).collect()));
                }
                self.find_window();
                let state = self.arrived.remove(&pc).unwrap_or_default();
                // The interpreter knows nothing of what is in the machine's registers, and a loop's end is not known at its start.
                let fresh = self.shape.fresh.contains(&pc) && (self.inner.is_none() || pc > 0);
                self.restore(if fresh { State { named: state.named, ..State::default() } } else { state });
                self.copies.0.clear();
                self.facts = self.shape.facts.get(&pc).cloned().unwrap_or_else(Facts::of_none);
                let first = self.first();
                self.marks.counts.insert(block, self.facts.counts().map(|r| offset((first + r) * 8)).collect());
                open = true;
            }
            if open && self.source.is_unrun(pc) {
                // Nor did what comes next, up to where control comes from elsewhere.
                let pc = self.b.ins().iconst(I32, i64::try_from(pc).ok()?);
                self.b.ins().jump(self.inner.map_or(self.stray, |inner| inner.apart), &[BlockArg::Value(pc)]);
                open = false;
            } else if open {
                self.prune();
                let w = self.source.code.insns[pc];
                let made = self.b.func.dfg.num_blocks();
                open = self.instruction(w)?;
                self.note_counts(made, w);
                if open && let Some(op) = w.op() {
                    self.copies.pass(op, w);
                }
                self.facts.pass(self.source, w);
            }
        }
        (!open).then_some(())
    }

    /// Notes what is a [`Fact::Count`] both before and after the instruction `w`, and so at all times between, for the blocks from number `made` on, which
    /// are its own. Cold ones may be for others too.
    fn note_counts(&mut self, made: usize, w: Insn) {
        let to = self.b.func.dfg.num_blocks();
        let mut blocks = (made..to).filter_map(|i| u32::try_from(i).ok().and_then(Block::with_number)).filter(|&block| !self.b.func.layout.is_cold(block)).peekable();
        if blocks.peek().is_none() {
            return;
        }
        let (first, mut after) = (self.first(), self.facts.clone());
        after.pass(self.source, w);
        let all: Rc<[i32]> = self.facts.counts().filter(|&r| after.of(r) >= Fact::Count).map(|r| offset((first + r) * 8)).collect();
        if !all.is_empty() {
            // Those of a merged function have its own registers already.
            let counts = &mut self.marks.counts;
            blocks.for_each(|block| _ = counts.entry(block).and_modify(|own| *own = own.iter().chain(&*all).copied().collect()).or_insert_with(|| Rc::clone(&all)));
        }
    }

    fn table(&mut self, which: Value, blocks: &[Block], other: Block) {
        let calls: Vec<_> = blocks.iter().map(|&t| self.b.func.dfg.block_call(t, &[])).collect();
        let other = self.b.func.dfg.block_call(other, &[]);
        let table = self.b.create_jump_table(JumpTableData::new(other, &calls));
        self.b.ins().br_table(which, table);
    }

    // ---- values ----

    /// A new block, for code that runs as often as that at hand.
    fn block(&mut self) -> Block {
        if self.is_cold() { self.cold() } else { self.b.create_block() }
    }

    fn cold(&mut self) -> Block {
        let block = self.b.create_block();
        self.b.set_cold_block(block);
        block
    }

    fn bits(&mut self, bits: u64) -> Value {
        self.b.ins().iconst(I64, bits.cast_signed())
    }

    fn int(&mut self, int: i32) -> Value {
        self.b.ins().iconst(I32, i64::from(int.cast_unsigned()))
    }

    fn load(&mut self, ty: Type, base: Value, offset: usize) -> Value {
        self.b.ins().load(ty, MemFlagsData::trusted(), base, i32::try_from(offset).expect("offsets are small"))
    }

    /// A field of the `MachineCtx`.
    fn of_context(&mut self, ty: Type, offset: usize) -> Value {
        self.load(ty, self.ctx, offset)
    }

    fn store(&mut self, v: Value, base: Value, offset: usize) {
        self.b.ins().store(MemFlagsData::trusted(), v, base, i32::try_from(offset).expect("offsets are small"));
    }

    fn known(&self, r: usize) -> Known {
        let known = self.known.get(&r).copied().unwrap_or_default();
        let fact = self.fact(r);
        let object = known.word.is_some_and(|word| self.seen.contains_key(&word));
        let tag = match fact {
            Fact::Context => Some(tag(ValueTag::CONTEXT)),
            Fact::Object => Some(tag(ValueTag::OBJECT)),
            Fact::Bool => Some(tag(ValueTag::BOOL)),
            _ => known.tag.or(object.then_some(tag(ValueTag::OBJECT))),
        };
        Known { number: known.number || fact >= Fact::Number, tag, ..known }
    }

    /// What the bytecode says of a register.
    fn fact(&self, r: usize) -> Fact {
        r.checked_sub(self.first()).map_or(Fact::Nothing, |r| self.facts.of(r))
    }

    /// Where the registers of the function whose instructions these are begin in the frame's.
    fn first(&self) -> usize {
        self.inner.map_or(0, |inner| inner.win)
    }

    /// The typed arrays may be elsewhere now, and global variables may be others.
    fn forget_views(&mut self) {
        if !self.views.is_empty() || !self.globals.is_empty() || !self.above.is_empty() {
            let none = self.b.ins().iconst(I64, NO_VALUE);
            for var in self.views.values().map(|&[word, _]| word).chain(self.globals.values().copied()).chain(self.above.iter().copied()) {
                self.b.def_var(var, none);
            }
        }
    }

    /// Something was written to an object, which may be the global one.
    fn forget_globals(&mut self) {
        if !self.globals.is_empty() {
            let none = self.b.ins().iconst(I64, NO_VALUE);
            for &var in self.globals.values() {
                self.b.def_var(var, none);
            }
        }
    }

    fn word(&mut self, r: usize) -> Value {
        let known = self.known(r);
        let word = match known {
            Known { word: Some(word), .. } => return word,
            Known { constant: Some(bits), .. } => self.bits(bits),
            _ => self.load(I64, self.window, r * 8),
        };
        self.known.insert(r, Known { word: Some(word), ..known });
        word
    }

    fn float(&mut self, r: usize) -> Value {
        let known = self.known(r);
        let float = match known {
            Known { float: Some(float), int, .. } => {
                self.see_whole(r, float, int);
                return float;
            }
            Known { constant: Some(bits), .. } => self.b.ins().f64const(f64::from_bits(bits)),
            Known { word: Some(word), .. } => self.b.ins().bitcast(F64, MemFlagsData::new(), word),
            _ => self.load(F64, self.window, r * 8),
        };
        self.known.insert(r, Known { float: Some(float), ..known });
        self.see_whole(r, float, known.int);
        float
    }

    /// Notes that `float`, which is what register `r` has, is an integer, if that is known.
    fn see_whole(&mut self, r: usize, float: Value, int: Option<Value>) {
        if self.known(r).constant.is_some() {
            // The instruction says more.
            return;
        }
        if let Some(int) = int {
            self.whole.insert(float, Whole::Int(int));
            return;
        }
        let fact = self.fact(r);
        if fact >= Fact::Count {
            self.whole.entry(float).or_insert(Whole::Of(fact));
        }
    }

    fn put(&mut self, r: usize, v: Value, known: Known) {
        self.store(v, self.window, r * 8);
        self.known.insert(r, known);
    }

    fn put_constant(&mut self, r: usize, bits: u64) {
        let word = self.bits(bits);
        self.put(r, word, Known { word: Some(word), ..Known::constant(bits) });
    }

    fn put_truth(&mut self, r: usize, truth: Value) {
        let wide = self.b.ins().uextend(I64, truth);
        let word = self.b.ins().iadd_imm_s(wide, ValueBits::FALSE.cast_signed());
        self.put(r, word, Known { truth: Some(truth), tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
    }

    /// Forgets what is only so until something else runs. Where objects are is not: a collection has all machine code left.
    fn moved(&mut self) {
        // Else whatever runs has its own frame by then, and nobody comes back from there.
        if self.inner.is_none() || self.frames {
            self.seen.values_mut().for_each(|seen| (seen.shape, seen.list, seen.open, seen.store, seen.marks) = (None, None, false, None, None));
            self.current = false;
        }
    }

    /// Forgets all that is known of the function's registers. Nothing writes to those of the functions that it is merged into.
    fn forget(&mut self) {
        let first = self.first();
        self.known.retain(|&r, _| r < first);
        self.moved();
    }

    /// Forgets what a call may have changed, which has its window at register `win` and writes to `ret`.
    fn forget_from(&mut self, win: usize, ret: usize) {
        self.known.retain(|&r, _| r < win && r != ret);
        self.moved();
    }

    /// Whether what the instruction at hand is checked for stays known after it: if it is not so, control never comes there.
    fn sticks(&self) -> bool {
        self.inner.is_some() && !self.frames || self.source.trusts(self.pc)
    }

    /// Notes that the object `word`, which `shapes` is for, has the shape `shape`, if all that control goes on with was checked for it.
    fn learn(&mut self, word: Value, shapes: &Shapes, shape: usize) {
        if self.sticks() {
            let seen = self.seen.entry(word).or_default();
            seen.plain |= shapes.plain;
            seen.shape = Some(shape);
        }
    }

    fn seen(&self, r: usize) -> Seen {
        self.known(r).word.and_then(|word| self.seen.get(&word)).copied().unwrap_or_default()
    }

    // ---- the interpreter's part ----

    /// Has the interpreter run instruction `self.pc` as `op`, and gives what that returned. In a merged function control does not come back from there.
    fn call(&mut self, op: Op) -> Value {
        if let Some(inner) = self.inner {
            return self.apart(inner);
        }
        self.call_here(op)
    }

    /// As [`Self::call`], also in a merged function, which has to have its frame.
    fn call_here(&mut self, op: Op) -> Value {
        let steps = self.of_context(I64, MachineCtx::STEPS);
        let step = self.load(I64, steps, usize::from(op.code()) * 8);
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
        let status = self.native(self.step, step, pc, None);
        self.forget_views();
        status
    }

    /// Opens the frames of the merged functions whose instructions these are, if there are any, as [`Self::close`] ends that.
    fn open(&mut self) {
        let Some(inner) = self.inner else { return };
        (self.opened, self.framed) = (true, true);
        // What there is to know of them follows from the site.
        let frame = self.of_context(I64, MachineCtx::FRAME);
        nowhere(&mut self.b, frame);
        let last = self.b.ins().iadd_imm_s(frame, i64::try_from(inner.depth * CallLayout::FRAME).unwrap_or(0));
        let note = self.b.ins().iconst(I64, CallLayout::note_merged(inner.site, inner.depth));
        self.store(note, last, CallLayout::NOTE);
        self.store(last, self.ctx, MachineCtx::FRAME);
        let window = self.b.ins().iadd_imm_s(self.window, i64::try_from(inner.win * 8).unwrap_or(0));
        self.b.ins().set_pinned_reg(window);
    }

    /// Closes the frames that [`Self::open`] opened.
    fn close(&mut self) {
        let Some(inner) = self.inner else { return };
        let window = self.b.ins().get_pinned_reg(I64);
        let window = self.b.ins().iadd_imm_s(window, -i64::try_from(inner.win * 8).unwrap_or(0));
        self.b.ins().set_pinned_reg(window);
        self.close_frames();
    }

    fn close_frames(&mut self) {
        self.framed = false;
        let Some(inner) = self.inner else { return };
        let frame = self.of_context(I64, MachineCtx::FRAME);
        let frame = self.b.ins().iadd_imm_s(frame, -i64::try_from(inner.depth * CallLayout::FRAME).unwrap_or(0));
        self.store(frame, self.ctx, MachineCtx::FRAME);
    }

    /// Where the interpreter goes on after the instruction at hand, which it just ran, if what comes next is not made for what came of it.
    fn after(&mut self) -> Block {
        let Some(inner) = self.inner else { return self.exit };
        let block = self.cold();
        self.after.push((block, inner.apart, self.pc + 1));
        block
    }

    /// Leaves the function merged here for one with a frame, which goes on with the instruction at hand. What comes next is never run.
    fn apart(&mut self, inner: Inner) -> Value {
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
        self.b.ins().jump(inner.apart, &[BlockArg::Value(pc)]);
        let never = self.cold();
        self.b.switch_to_block(never);
        self.int(0)
    }

    /// Whether the code at hand is hardly ever to run.
    fn is_cold(&self) -> bool {
        self.b.current_block().is_some_and(|block| self.b.func.layout.is_cold(block))
    }

    /// Takes the address of the registers from where it always is, so that it need not be kept anywhere else during a call.
    fn find_window(&mut self) {
        self.window = self.b.ins().get_pinned_reg(I64);
    }

    /// The call writes to no register. It may still look at those that say which functions the open frames are for.
    fn reads(&mut self, call: ir::Inst) {
        if !self.framed {
            self.marks.reads.insert(call);
        }
    }

    /// Calls a function of the executor's, of the type `kind`, with the context, `x` and `y`.
    fn native(&mut self, kind: SigRef, to: Value, x: Value, y: Option<Value>) -> Value {
        let result = self.b.func.dfg.signatures[kind].returns[0].value_type;
        if !self.is_cold() {
            let given: Vec<Value> = [self.ctx, x].into_iter().chain(y).collect();
            let call = self.b.ins().call_indirect(kind, to, &given);
            if [self.find, self.answer, self.import].contains(&kind) {
                self.reads(call);
            }
            return self.b.inst_results(call)[0];
        }
        // These only look something up.
        let reads = [self.find, self.answer, self.import].contains(&kind);
        let careful = self.of_context(I64, MachineCtx::CAREFUL);
        let y = match y {
            Some(y) if self.b.func.dfg.value_type(y) == I64 => y,
            Some(y) => self.b.ins().uextend(I64, y),
            // Then the function does not look at it.
            None => self.ctx,
        };
        // One that takes only a half does not look at the other.
        let x = if self.b.func.dfg.value_type(x) == I64 { x } else { self.b.ins().uextend(I64, x) };
        let call = self.b.ins().call_indirect(self.careful, careful, &[to, self.ctx, x, y]);
        if reads {
            self.reads(call);
        }
        self.of_context(result, MachineCtx::CAME)
    }

    /// One of the executor's other functions.
    fn helper(&mut self, which: usize) -> Value {
        let helpers = self.of_context(I64, MachineCtx::HELPERS);
        self.load(I64, helpers, which)
    }

    /// Has the interpreter run the instruction and go on after it, or go on with it in a merged function. The current block ends here.
    fn leave(&mut self, op: Op) {
        if self.inner.is_some() {
            self.call(op);
            self.b.ins().jump(self.exit, &[]);
            return;
        }
        let which = usize::from(Shape::calls(op));
        let to = if let Some(to) = self.leaves[which] {
            to
        } else {
            let to = self.cold();
            self.b.append_block_param(to, I32);
            self.b.append_block_param(to, I32);
            *self.leaves[which].insert(to)
        };
        let [pc, step] = [self.pc, usize::from(op.code()) * 8].map(|n| self.b.ins().iconst(I32, i64::try_from(n).unwrap_or(0)));
        self.b.ins().jump(to, &[BlockArg::Value(pc), BlockArg::Value(step)]);
    }

    /// Where all instructions go that the interpreter is to run and go on after. There are many, and hardly any is ever left.
    fn leaving(&mut self) {
        for (calls, to) in [false, true].into_iter().zip(std::mem::take(&mut self.leaves)) {
            let Some(to) = to else { continue };
            self.b.switch_to_block(to);
            let &[pc, step] = self.b.block_params(to) else { unreachable!("its two parameters") };
            if calls {
                let helper = self.helper(Helpers::MISSES);
                self.native(self.step, helper, pc, None);
            }
            let steps = self.of_context(I64, MachineCtx::STEPS);
            let step = self.b.ins().uextend(I64, step);
            let step = self.b.ins().iadd(steps, step);
            let step = self.load(I64, step, 0);
            let status = self.native(self.step, step, pc, None);
            let done = self.cold();
            let leaves = self.b.ins().icmp_imm_s(IntCC::Equal, status, i64::from(MachineCtx::LEAVE));
            self.b.ins().brif(leaves, self.exit, &[], done, &[]);
            self.b.switch_to_block(done);
            let helper = self.helper(Helpers::MISSED);
            self.native(self.step, helper, pc, None);
            self.b.ins().jump(self.exit, &[]);
        }
    }

    /// Has the interpreter run the instruction, for what the machine code is not made for. If this is true, it goes on in the current block then;
    /// else that ends here.
    fn back_after(&mut self, op: Op) -> bool {
        if self.sticks() {
            self.leave(op);
            return false;
        }
        self.step(op);
        self.moved();
        true
    }

    /// The interpreter runs the instruction, which does not jump.
    fn step(&mut self, op: Op) {
        self.unname();
        if self.inner.is_some() && self.frames {
            self.open();
            let status = self.call_here(op);
            self.stay(status);
            return self.close();
        }
        let status = self.call(op);
        self.stay(status);
    }

    /// What a call of the runtime does for an async function, for [`Helpers::WAITING`].
    fn waits(w: Insn) -> Option<u32> {
        match Runtime::from_u16(w.d())? {
            Runtime::InlineAsyncFunctionEnter => Some(Helpers::STARTS),
            Runtime::InlineAsyncFunctionAwait => Some(Helpers::WAITS),
            Runtime::InlineAsyncFunctionResolve => Some(Helpers::ENDS),
            _ => None,
        }
    }

    /// Leaves the machine code if `status` is to.
    fn stay(&mut self, status: Value) {
        let next = if self.is_cold() { self.cold() } else { self.block() };
        self.b.ins().brif(status, self.exit, &[], next, &[]);
        self.b.switch_to_block(next);
    }

    /// Goes on in `next` if `common`, and has the interpreter run the instruction if not. The current block is then the
    /// one after that; `next` still needs its end.
    fn unless(&mut self, common: Value, next: Block) {
        let slow = self.cold();
        self.b.ins().brif(common, next, &[], slow, &[]);
        self.b.switch_to_block(slow);
    }

    /// The interpreter runs the instruction, whatever it does to the registers.
    fn hand_over(&mut self, op: Op) {
        self.step(op);
        self.find_window();
        self.forget();
    }

    /// Does what `common` makes code for; where that goes to the block it is given, the interpreter runs the instruction, which goes on after it.
    fn common_or_step(&mut self, op: Op, common: impl FnOnce(&mut Self, Block)) {
        let (other, done) = (self.cold(), self.block());
        let before = self.state();
        common(self, other);
        self.b.ins().jump(done, &[]);
        let after = self.state();
        self.b.switch_to_block(other);
        self.restore(before);
        self.step(op);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.restore(after);
        self.find_window();
        self.moved();
    }

    /// The interpreter runs the instruction, which writes to no register but `d`.
    fn hand_over_for(&mut self, op: Op, d: usize) {
        self.step(op);
        self.find_window();
        self.moved();
        self.known.remove(&d);
    }

    /// As `hand_over_for` for one that writes no register.
    fn hand_over_quietly(&mut self, op: Op) {
        self.step(op);
        self.find_window();
        self.moved();
    }

    /// Forgets the objects that no register has any more: what is known is copied wherever ways part.
    fn prune(&mut self) {
        if self.seen.len() > 16.max(2 * self.known.len()) {
            let words: HashSet<Value> = self.known.values().filter_map(|known| known.word).collect();
            self.seen.retain(|word, _| words.contains(word));
        }
    }

    fn state(&self) -> State {
        State { known: self.known.clone(), seen: self.seen.clone(), current: self.current, named: self.named }
    }

    fn restore(&mut self, state: State) {
        (self.known, self.seen, self.current, self.named) = (state.known, state.seen, state.current, state.named);
    }

    /// Where control is now, more may happen than [`Named`] outlasts.
    fn unname(&mut self) {
        if let Some(Named { place, .. }) = self.names {
            let none = self.b.ins().iconst(I64, 0);
            self.b.def_var(place, none);
        }
    }

    /// Nothing that comes next is to go by [`Named`].
    fn forget_named(&mut self) {
        self.unname();
        self.named = false;
    }

    /// Where the property `key` of `object` is, if the loop over its keys has just found that; goes to `other` if not. None if there is no such loop.
    fn place_named(&mut self, object: Value, key: Value, other: Block) -> Option<Value> {
        let [of, name, at] = self.names.filter(|_| self.named).map(|named| [named.object, named.name, named.place].map(|var| self.b.use_var(var)))?;
        let differs = self.b.ins().bxor(object, of);
        let another = self.b.ins().bxor(key, name);
        let differs = self.b.ins().bor(differs, another);
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, differs, 0);
        self.need(same, other);
        self.need(at, other);
        Some(at)
    }

    /// Whether [`Named`] outlasts the instruction `w`, but where [`Self::unname`] says no.
    fn outlasts(&self, w: Insn, op: Op) -> bool {
        match op {
            _ if Self::of_proxies(self.source, self.pc, op) => false,
            Op::Call | Op::CallNamed => self.asks_own(w),
            // Any other is found without a script, or by the interpreter.
            Op::GetNamed => !matches!(self.source.hint(self.pc), Hint::Accessor { .. }),
            _ => Named::outlasts(op),
        }
    }

    /// Whether the call `w` asks for an own property, and what it calls is found without a script.
    fn asks_own(&self, w: Insn) -> bool {
        matches!(self.only_asks(w), Some(Asks::HasOwn | Asks::HasOwnOf | Asks::HasOwnCalled))
            && !matches!(self.source.hint(self.pc), Hint::Accessor { .. })
    }

    /// Notes that control goes from here to where `to` says, with all that is known now.
    fn arrive(&mut self, to: usize) {
        let state = self.state();
        match self.arrived.entry(to) {
            std::collections::hash_map::Entry::Occupied(mut there) => there.get_mut().meet(&state),
            std::collections::hash_map::Entry::Vacant(place) => {
                place.insert(state);
            }
        }
    }

    /// What comes next is never run.
    fn never(&mut self) {
        let never = self.cold();
        self.b.switch_to_block(never);
    }

    /// The block of the instruction at `to`, where control goes from here with all that is known now.
    fn toward(&mut self, to: usize) -> Option<Block> {
        let block = *self.at.get(&to)?;
        self.arrive(to);
        Some(block)
    }

    /// Goes to the instruction at `to`.
    fn goto(&mut self, to: usize) -> Option<()> {
        let block = self.toward(to)?;
        self.b.ins().jump(block, &[]);
        Some(())
    }

    /// Goes to `to` if `cond`, else on.
    fn branch(&mut self, cond: Value, to: usize) -> Option<()> {
        let (to, next) = (self.toward(to)?, self.block());
        self.b.ins().brif(cond, to, &[], next, &[]);
        self.b.switch_to_block(next);
        Some(())
    }

    /// The interpreter runs a branch, in the current block: to `to`, or on in `next`.
    fn step_branch(&mut self, op: Op, to: usize, next: Block) -> Option<()> {
        if self.sticks() {
            self.leave(op);
            return Some(());
        }
        const { assert!(MachineCtx::NEXT == 0 && MachineCtx::LEAVE == 1 && MachineCtx::JUMPED == 2) };
        // Whether a value counts as true is found without a script.
        let quiet = matches!(op, Op::JumpIfTrue | Op::JumpIfFalse);
        if self.inner.is_none() {
            let status = self.call(op);
            if !quiet {
                self.moved();
            }
            let to = self.toward(to)?;
            self.table(status, &[next, self.exit], to);
            return Some(());
        }
        self.open();
        let status = self.call_here(op);
        if !quiet {
            self.moved();
        }
        let to = self.toward(to)?;
        let (goes, stays) = (self.cold(), self.cold());
        self.table(status, &[stays, self.exit], goes);
        for (block, then) in [(goes, to), (stays, next)] {
            self.b.switch_to_block(block);
            self.close();
            self.b.ins().jump(then, &[]);
        }
        Some(())
    }

    /// Takes the back edge to `to`: looks now and then whether the executor wants something.
    fn back(&mut self, to: usize) -> Option<()> {
        let head = *self.at.get(&to)?;
        /// So many instructions run in loops before they are taken off what is granted: that is in memory, and each time would wait for the last one.
        const MANY: i64 = 256;
        let turns = self.b.use_var(self.turns);
        let length = i64::try_from(self.pc + 1 - to).ok()?;
        let turns = self.b.ins().iadd_imm_s(turns, length);
        self.b.def_var(self.turns, turns);
        let few = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, turns, MANY);
        let (count, look) = (self.block(), self.cold());
        self.b.ins().brif(few, head, &[], count, &[]);
        self.b.switch_to_block(count);
        let tick = self.of_context(I64, MachineCtx::TICK);
        let left = self.load(I64, tick, 0);
        let left = self.b.ins().isub(left, turns);
        self.store(left, tick, 0);
        let none = self.b.ins().iconst(I64, 0);
        self.b.def_var(self.turns, none);
        let more = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, left, 0);
        self.b.ins().brif(more, head, &[], look, &[]);
        self.b.switch_to_block(look);
        let status = self.call(Op::JumpLoop);
        let leaves = self.b.ins().icmp_imm_s(IntCC::Equal, status, i64::from(MachineCtx::LEAVE));
        self.b.ins().brif(leaves, self.exit, &[], head, &[]);
        Some(())
    }

    // ---- numbers ----

    /// Whether the word in `float` is a number other than NaN.
    fn ordered(&mut self, float: Value) -> Value {
        self.b.ins().fcmp(FloatCC::Ordered, float, float)
    }

    /// How many bits the number `v` has at most, without its sign, if it is seen to be an integer that a float is exact for. Then it is no NaN.
    /// `steps` counts what was looked at.
    fn exact(&self, v: Value, steps: &mut usize) -> Option<u32> {
        *steps += 1;
        if *steps > Self::STEPS {
            return None;
        }
        if let Some(whole) = self.whole.get(&v) {
            return Some(match *whole {
                Whole::Int(int) => self.bits_of(int),
                // As far as 2^32, and that too.
                Whole::Of(Fact::Small) => 33,
                Whole::Of(_) => COUNT_BITS,
            });
        }
        let ValueDef::Result(inst, 0) = self.b.func.dfg.value_def(v) else { return None };
        let bits = match self.b.func.dfg.insts[inst] {
            InstructionData::Unary { opcode: Opcode::FcvtFromSint | Opcode::FcvtFromUint, arg } if self.b.func.dfg.value_type(arg) == I32 => self.bits_of(arg),
            InstructionData::UnaryIeee64 { opcode: Opcode::F64const, imm } => {
                let n = f64::from_bits(imm.bits());
                if n.fract() != 0.0 || n.abs() > f64::from(u32::MAX) {
                    return None;
                }
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked")]
                let n = n.abs() as u64;
                u64::BITS - n.leading_zeros()
            }
            InstructionData::Binary { opcode: Opcode::Fadd | Opcode::Fsub, args: [a, b] } => self.exact(a, steps)?.max(self.exact(b, steps)?) + 1,
            InstructionData::Binary { opcode: Opcode::Fmul, args: [a, b] } => self.exact(a, steps)? + self.exact(b, steps)?,
            _ => return None,
        };
        (bits <= 53).then_some(bits)
    }

    /// How many bits an integer of 32 bits has at most, without its sign.
    fn bits_of(&self, int: Value) -> u32 {
        let dfg = &self.b.func.dfg;
        let constant = |v: Value| match dfg.value_def(v) {
            ValueDef::Result(inst, _) => match dfg.insts[inst] {
                InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => u32::try_from(imm.bits()).ok(),
                _ => None,
            },
            _ => None,
        };
        let ValueDef::Result(inst, _) = dfg.value_def(int) else { return 32 };
        match dfg.insts[inst] {
            // Without the upper bit it has no sign.
            InstructionData::Binary { opcode: Opcode::Band, args: [a, b] } => match constant(b).or_else(|| constant(a)) {
                Some(mask) => 32 - mask.leading_zeros(),
                None => 32,
            },
            InstructionData::Load { opcode: Opcode::Uload8, .. } => 8,
            InstructionData::Load { opcode: Opcode::Sload8, .. } => 8,
            InstructionData::Load { opcode: Opcode::Uload16 | Opcode::Sload16, .. } => 16,
            _ => 32,
        }
    }

    /// The low 32 bits of a number for which [`Self::exact`] gives something.
    fn exact_low(&mut self, v: Value) -> Value {
        match self.whole.get(&v) {
            Some(&Whole::Int(int)) => return int,
            Some(Whole::Of(_)) => {
                // Loops keep them as integers of 64 bits.
                if let ValueDef::Result(inst, _) = self.b.func.dfg.value_def(v)
                    && let InstructionData::Unary { opcode: Opcode::FcvtFromSint | Opcode::FcvtFromUint, arg } = self.b.func.dfg.insts[inst]
                {
                    return if self.b.func.dfg.value_type(arg) == I64 { self.b.ins().ireduce(I32, arg) } else { arg };
                }
                return self.nearest(v);
            }
            None => {}
        }
        if let ValueDef::Result(inst, _) = self.b.func.dfg.value_def(v) {
            match self.b.func.dfg.insts[inst] {
                InstructionData::Unary { opcode: Opcode::FcvtFromSint | Opcode::FcvtFromUint, arg } => return arg,
                InstructionData::UnaryIeee64 { imm, .. } => {
                    #[expect(clippy::cast_possible_truncation, reason = "an integer, and the low bits are asked for")]
                    return self.int(f64::from_bits(imm.bits()) as i64 as i32);
                }
                InstructionData::Binary { opcode, args } => {
                    let [a, b] = args.map(|v| self.exact_low(v));
                    return match opcode {
                        Opcode::Fadd => self.b.ins().iadd(a, b),
                        Opcode::Fsub => self.b.ins().isub(a, b),
                        _ => self.b.ins().imul(a, b),
                    };
                }
                _ => {}
            }
        }
        self.nearest(v)
    }

    /// `make` of two numbers, unless it gives none: then the interpreter runs the instruction.
    fn arithmetic(&mut self, op: Op, d: usize, x: Value, y: Value, make: impl FnOnce(&mut Self, Value, Value) -> Value) {
        let made = make(self, x, y);
        let w = self.source.code.insns[self.pc];
        if self.facts.made(self.source, op, w) >= Fact::Whole || self.exact(made, &mut 0).is_some() {
            return self.put(d, made, Known { float: Some(made), number: true, ..Known::default() });
        }
        let fine = self.ordered(made);
        self.number_or_step(op, d, made, fine);
        // With an integer of 32 bits a larger one may give a sum that is no float, but rounded to one.
        let small = |v| self.exact(v, &mut 0).is_some_and(|bits| bits < f64::MANTISSA_DIGITS);
        let sum = match op {
            Op::Add if small(x) => (x, y, false),
            Op::Add if small(y) => (y, x, false),
            Op::Sub if small(x) => (x, y, true),
            _ => return,
        };
        if let Some(float) = self.known(d).float {
            self.sums.insert(float, sum);
        }
    }

    /// Writes `made` to `d` if `fine`. If not, the interpreter runs the instruction.
    fn number_or_step(&mut self, op: Op, d: usize, made: Value, fine: Value) {
        let (done, next) = (self.block(), self.block());
        let out = self.b.append_block_param(done, F64);
        // Only an addition is likely to give something else than a number.
        let sure = op != Op::Add || self.sticks();
        let w = self.source.code.insns[self.pc];
        // Read before the common case parts from the others.
        let terms = (!sure).then(|| ([w.a(), w.b()].map(|r| self.first() + usize::from(r)).map(|r| self.word(r)), self.block()));
        self.unless(fine, next);
        if let Some((terms, add)) = terms {
            // It came here before, so that this is no rare way.
            self.b.ins().jump(add, &[]);
            self.b.switch_to_block(add);
            self.add_texts(d, terms, done);
        }
        if self.back_after(op) {
            let other = self.load(F64, self.window, d * 8);
            if sure {
                let word = self.b.ins().bitcast(I64, MemFlagsData::new(), other);
                let number = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, ValueBits::BOXED_MIN.cast_signed());
                let after = self.after();
                self.b.ins().brif(number, done, &[BlockArg::Value(other)], after, &[]);
            } else {
                self.b.ins().jump(done, &[BlockArg::Value(other)]);
            }
        }
        self.b.switch_to_block(next);
        self.store(made, self.window, d * 8);
        self.b.ins().jump(done, &[BlockArg::Value(made)]);
        self.b.switch_to_block(done);
        self.known.insert(d, Known { float: Some(out), number: sure, ..Known::default() });
    }

    /// Adds `x` and `y` if one is a text, and goes to `done` then.
    fn add_texts(&mut self, d: usize, [x, y]: [Value; 2], done: Block) {
        let other = self.cold();
        let helper = self.helper(Helpers::ADD);
        let made = self.native(self.answer, helper, x, Some(y));
        let is = self.b.ins().icmp_imm_s(IntCC::NotEqual, made, ValueBits::UNINIT.cast_signed());
        self.need(is, other);
        self.store(made, self.window, d * 8);
        let float = self.b.ins().bitcast(F64, MemFlagsData::new(), made);
        self.b.ins().jump(done, &[BlockArg::Value(float)]);
        self.b.switch_to_block(other);
    }

    /// `float` as an integer of 64 bits, and whether it is one of less than 51.
    fn integer(&mut self, float: Value) -> (Value, Value) {
        let shift = self.b.ins().f64const(TO_INTEGER);
        let moved = self.b.ins().fadd(float, shift);
        let back = self.b.ins().fsub(moved, shift);
        let is = self.b.ins().fcmp(FloatCC::Equal, back, float);
        let word = self.b.ins().bitcast(I64, MemFlagsData::new(), moved);
        // A larger one comes back the same too, but moved the exponent.
        let exponent = self.b.ins().ushr_imm_u(word, 52);
        let small = self.b.ins().icmp_imm_s(IntCC::Equal, exponent, (TO_INTEGER.to_bits() >> 52).cast_signed());
        let is = self.b.ins().band(is, small);
        (self.b.ins().iadd_imm_s(word, TO_INTEGER.to_bits().cast_signed().wrapping_neg()), is)
    }

    /// The [`Fact::Whole`] or [`Fact::Index`] in register `r` as an integer of 64 bits, if it is one. Of a number below zero or above 2^51, and of
    /// `undefined`, comes one that is larger than 2^50 when taken without a sign.
    fn wide(&mut self, r: usize) -> Option<Value> {
        if !matches!(self.fact(r), Fact::Index | Fact::Whole | Fact::Count | Fact::Small) {
            return None;
        }
        if let Some(wide) = self.known(r).wide {
            return Some(wide);
        }
        let float = self.float(r);
        let shift = self.b.ins().f64const(TO_INTEGER);
        let moved = self.b.ins().fadd(float, shift);
        let word = self.b.ins().bitcast(I64, MemFlagsData::new(), moved);
        let wide = self.b.ins().iadd_imm_s(word, TO_INTEGER.to_bits().cast_signed().wrapping_neg());
        self.known.insert(r, Known { wide: Some(wide), ..self.known(r) });
        Some(wide)
    }

    /// The number in register `r` as an index, and whether it is one of 32 bits, unless it is good as it is: no length is as large as what comes
    /// of another number then.
    fn index(&mut self, r: usize) -> (Value, Option<Value>) {
        if let Some(int) = self.known(r).int {
            return (self.b.ins().sextend(I64, int), None);
        }
        if let Some(n) = self.known(r).constant.filter(|_| self.known(r).number).map(f64::from_bits)
            && n.fract() == 0.0
            && n.abs() < 2f64.powi(50)
        {
            #[expect(clippy::cast_possible_truncation, reason = "checked")]
            return (self.b.ins().iconst(I64, n as i64), None);
        }
        if let Some(wide) = self.wide(r) {
            return (wide, None);
        }
        let word = self.known(r).word;
        let float = self.float(r);
        let (int, is) = if let Some(word) = word {
            // One comparison, and not whether it is a number at all. It leaves out -0.
            let int = self.nearest(float);
            let back = self.b.ins().fcvt_from_sint(F64, int);
            let back = self.b.ins().bitcast(I64, MemFlagsData::new(), back);
            (int, self.b.ins().icmp(IntCC::Equal, back, word))
        } else {
            self.small(float)
        };
        (self.b.ins().sextend(I64, int), Some(is))
    }

    /// A number as an integer of 32 bits, and whether it is one.
    fn small(&mut self, float: Value) -> (Value, Value) {
        let int = self.nearest(float);
        let back = self.b.ins().fcvt_from_sint(F64, int);
        (int, self.b.ins().fcmp(FloatCC::Equal, back, float))
    }

    /// The low 32 bits of an integer of less than 51 bits. Of another number it is any.
    fn nearest(&mut self, float: Value) -> Value {
        let shift = self.b.ins().f64const(TO_INTEGER);
        let moved = self.b.ins().fadd(float, shift);
        let word = self.b.ins().bitcast(I64, MemFlagsData::new(), moved);
        self.b.ins().ireduce(I32, word)
    }

    /// The low 32 bits of the number in register `r` without its fraction, as operators on bits take them; goes to `ask` if that is a very large number,
    /// or none. That happens only if the second is true. Nothing is learned of the register between here and there.
    fn low(&mut self, r: usize, ask: Block) -> (Value, bool) {
        let known = self.known(r);
        if let Some(int) = known.int {
            return (int, false);
        }
        if let Some(n) = known.constant.filter(|_| known.number).map(f64::from_bits)
            && n.fract() == 0.0
            && n.abs() < 2f64.powi(50)
        {
            #[expect(clippy::cast_possible_truncation, reason = "checked, and the low bits are asked for")]
            return (self.int(n as i64 as i32), false);
        }
        if let Some((low, is)) = known.low {
            self.need(is, ask);
            return (low, true);
        }
        let float = self.float(r);
        if self.exact(float, &mut 0).is_some() {
            return (self.exact_low(float), false);
        }
        let (other, done) = (self.cold(), self.block());
        let out = self.b.append_block_param(done, I32);
        let (int, is) = if let Some(&(known, new, minus)) = self.sums.get(&float) {
            // Only what is new in the sum is looked at: in a loop that adds up, a look at the sum would wait for the one before it. If that is an integer
            // of 32 bits it was no text either, so that this is the sum.
            let (new, is) = self.small(new);
            let known = self.exact_low(known);
            (if minus { self.b.ins().isub(known, new) } else { self.b.ins().iadd(known, new) }, is)
        } else {
            self.small(float)
        };
        self.b.ins().brif(is, done, &[BlockArg::Value(int)], other, &[]);
        self.b.switch_to_block(other);
        let wide = self.b.ins().fcvt_to_sint_sat(I64, float);
        let size = self.b.ins().fabs(float);
        let most = self.b.ins().f64const(2f64.powi(62));
        let is = self.b.ins().fcmp(FloatCC::LessThan, size, most);
        let int = self.b.ins().ireduce(I32, wide);
        let none = self.cold();
        self.b.ins().brif(is, done, &[BlockArg::Value(int)], none, &[]);
        // `true` is 1, and `false`, `null` and `undefined` are 0. The interpreter would take it from there too.
        self.b.switch_to_block(none);
        const { assert!(ValueBits::TRUE == ValueBits::FALSE + 1 && ValueBits::FALSE & 1 == 0) };
        let word = self.load(I64, self.window, r * 8);
        let truth = self.b.ins().bxor_imm_s(word, ValueBits::FALSE.cast_signed());
        let is = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, truth, 2);
        let truth = self.b.ins().ireduce(I32, truth);
        let none = self.cold();
        self.b.ins().brif(is, done, &[BlockArg::Value(truth)], none, &[]);
        self.b.switch_to_block(none);
        let is = self.nullish(word);
        let zero = self.int(0);
        self.b.ins().brif(is, done, &[BlockArg::Value(zero)], ask, &[]);
        self.b.switch_to_block(done);
        (out, true)
    }

    /// Register `r` as an integer of 31 bits, and whether it is one: not -0, which has the sign of a negative number.
    fn natural(&mut self, r: usize) -> (Value, Value) {
        let float = self.float(r);
        let (int, same) = self.small(float);
        let positive = if self.fact(r) >= Fact::Count {
            self.b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, int, 0)
        } else {
            let word = self.word(r);
            self.b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, word, 0)
        };
        (int, self.b.ins().band(same, positive))
    }

    /// The rest of `a`, an integer of 31 bits, divided by `by`, which has no more: with a multiplication, as a division takes several times as long.
    /// Of an `a` with a sign it is any number.
    fn rest_by(&mut self, a: Value, by: u32) -> Value {
        if by.is_power_of_two() {
            return self.b.ins().band_imm_u(a, i64::from(by - 1));
        }
        // With 2^shift / by <= times < 2^shift / by + 1 and by <= 2^(shift - 31), what is too much stays below one part in `by` for all a < 2^31. Neither
        // `times`, of at most 2^32, nor the product, below 2^63, is too large.
        let shift = 31 + by.next_power_of_two().trailing_zeros();
        let times = (1u64 << shift).div_ceil(u64::from(by));
        let wide = self.b.ins().uextend(I64, a);
        let times = self.b.ins().iconst(I64, times.cast_signed());
        let product = self.b.ins().imul(wide, times);
        let quotient = self.b.ins().ushr_imm_u(product, i64::from(shift));
        let quotient = self.b.ins().ireduce(I32, quotient);
        let by = self.int(by.cast_signed());
        let whole = self.b.ins().imul(quotient, by);
        self.b.ins().isub(a, whole)
    }

    /// `make` of two integers of 32 bits; `unsigned`: whether what comes out is one without a sign. In `ask`, if anything goes there, the interpreter does it.
    fn integers(&mut self, op: Op, d: usize, (x, y): (Value, Value), ask: Option<Block>, unsigned: bool, make: impl FnOnce(&mut Self, Value, Value) -> Value) {
        let mut int = make(self, x, y);
        if let Some(ask) = ask {
            let done = self.block();
            self.b.ins().jump(done, &[BlockArg::Value(int)]);
            int = self.b.append_block_param(done, I32);
            self.b.switch_to_block(ask);
            if self.back_after(op) {
                // The interpreter gave the same kind of number, unless that was a BigInt.
                let other = self.load(F64, self.window, d * 8);
                let (wide, is) = self.integer(other);
                let low = self.b.ins().ireduce(I32, wide);
                let after = self.after();
                self.b.ins().brif(is, done, &[BlockArg::Value(low)], after, &[]);
            }
            self.b.switch_to_block(done);
        }
        // It is written again where the interpreter did.
        let float = if unsigned { self.b.ins().fcvt_from_uint(F64, int) } else { self.b.ins().fcvt_from_sint(F64, int) };
        self.put(d, float, Known { float: Some(float), int: (!unsigned).then_some(int), number: true, ..Known::default() });
    }

    // ---- comparisons and truth ----

    /// A comparison to `d`; false where an operand is NaN, as those go to the interpreter.
    fn compare(&mut self, op: Op, d: usize, cc: FloatCC, x: usize, y: usize) {
        let (a, b) = (self.float(x), self.float(y));
        let sure = self.known(x).number && self.known(y).number;
        if sure {
            let truth = self.b.ins().fcmp(cc, a, b);
            return self.put_truth(d, truth);
        }
        let ordered = self.b.ins().fcmp(FloatCC::Ordered, a, b);
        let (done, next) = (self.block(), self.block());
        let out = self.b.append_block_param(done, I8);
        // Read before the common case parts from the others.
        let words = (!self.sticks()).then(|| [self.word(x), self.word(y)]);
        self.unless(ordered, next);
        if let Some(words) = words {
            let other = self.cold();
            let truth = self.ordered_words(cc, words, other);
            let wide = self.b.ins().uextend(I64, truth);
            let word = self.b.ins().iadd_imm_s(wide, ValueBits::FALSE.cast_signed());
            self.store(word, self.window, d * 8);
            self.b.ins().jump(done, &[BlockArg::Value(truth)]);
            self.b.switch_to_block(other);
        }
        self.truth_by_step(op, d, |s| s.b.ins().fcmp(cc, a, b), out, (done, next));
    }

    /// Whether `x` and `y`, which are not both numbers, compare as `cc` says; goes to `other` if it takes the interpreter to find out.
    fn ordered_words(&mut self, cc: FloatCC, [x, y]: [Value; 2], other: Block) -> Value {
        let wanted = match cc {
            FloatCC::LessThan => Helpers::LESS,
            FloatCC::LessThanOrEqual => Helpers::LESS | Helpers::EQUAL,
            FloatCC::GreaterThan => Helpers::GREATER,
            FloatCC::GreaterThanOrEqual => Helpers::GREATER | Helpers::EQUAL,
            _ => unreachable!("no order"),
        };
        // It came here before, so that this is no rare way.
        let ask = self.block();
        self.b.ins().jump(ask, &[]);
        self.b.switch_to_block(ask);
        let helper = self.helper(Helpers::ORDER);
        let order = self.native(self.answer, helper, x, Some(y));
        self.need(order, other);
        let is = self.b.ins().band_imm_s(order, wanted);
        self.b.ins().icmp_imm_s(IntCC::NotEqual, is, 0)
    }

    /// Writes the boolean that `make` gives if `common`, else has the interpreter run the instruction, which gives a boolean too.
    fn truth_or_step(&mut self, op: Op, d: usize, common: Value, make: impl FnOnce(&mut Self) -> Value) {
        let (done, next) = (self.block(), self.block());
        let out = self.b.append_block_param(done, I8);
        self.unless(common, next);
        self.truth_by_step(op, d, make, out, (done, next));
    }

    /// The end of [`Self::truth_or_step`]: the current block is for what is not common, `next` for what is, and `out` the parameter of `done`.
    fn truth_by_step(&mut self, op: Op, d: usize, make: impl FnOnce(&mut Self) -> Value, out: Value, (done, next): (Block, Block)) {
        if self.back_after(op) {
            let word = self.load(I64, self.window, d * 8);
            let truth = self.b.ins().ireduce(I8, word);
            self.b.ins().jump(done, &[BlockArg::Value(truth)]);
        }
        self.b.switch_to_block(next);
        let truth = make(self);
        self.put_truth(d, truth);
        self.b.ins().jump(done, &[BlockArg::Value(truth)]);
        self.b.switch_to_block(done);
        self.known.insert(d, Known { truth: Some(out), tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
    }

    /// Goes to `to` if the comparison is `want`.
    fn compare_branch(&mut self, op: Op, cc: FloatCC, want: bool, (x, a): (usize, Value), (y, b): (Option<usize>, Value), to: usize) -> Option<()> {
        let number = |s: &Self, r: usize| s.known(r).number;
        let sure = number(self, x) && y.is_none_or(|y| number(self, y));
        let (target, next) = (self.toward(to)?, self.block());
        if !sure {
            // What is so is so of two numbers. Only of what is not it has to be asked.
            let cond = self.b.ins().fcmp(cc, a, b);
            let (yes, no) = if want { (target, next) } else { (next, target) };
            let (not, fast) = (self.block(), self.block());
            let words = (!self.sticks() && !matches!(cc, FloatCC::Equal | FloatCC::NotEqual)).then(|| {
                let y = match y {
                    Some(y) => self.word(y),
                    None => self.b.ins().bitcast(I64, MemFlagsData::new(), b),
                };
                [self.word(x), y]
            });
            self.b.ins().brif(cond, yes, &[], not, &[]);
            self.b.switch_to_block(not);
            let ordered = self.b.ins().fcmp(FloatCC::Ordered, a, b);
            self.unless(ordered, fast);
            if let Some(words) = words {
                let other = self.cold();
                let truth = self.ordered_words(cc, words, other);
                self.b.ins().brif(truth, yes, &[], no, &[]);
                self.b.switch_to_block(other);
            }
            self.step_branch(op, to, next)?;
            self.b.switch_to_block(fast);
            self.b.ins().jump(no, &[]);
            self.b.switch_to_block(next);
            if self.sticks() {
                for r in [Some(x), y].into_iter().flatten() {
                    self.known.entry(r).or_default().number = true;
                }
            }
            return Some(());
        }
        let cond = self.b.ins().fcmp(cc, a, b);
        if want {
            self.b.ins().brif(cond, target, &[], next, &[]);
        } else {
            self.b.ins().brif(cond, next, &[], target, &[]);
        }
        self.b.switch_to_block(next);
        Some(())
    }

    /// Whether the word of a value of this kind says whether two values are the same.
    fn identifies(tag_: u64) -> bool {
        const SAME: [u8; 6] = [ValueTag::UNDEFINED, ValueTag::NULL, ValueTag::BOOL, ValueTag::UNINIT, ValueTag::SYMBOL, ValueTag::OBJECT];
        SAME.iter().any(|&t| tag(t) == tag_)
    }

    /// `===` of two registers: either known at once (the block it is known in, with the boolean as its parameter), or for the
    /// interpreter to find out in the current block, if this is true.
    fn same(&mut self, x: usize, y: usize) -> (Block, bool) {
        let done = self.block();
        self.b.append_block_param(done, I8);
        let (kx, ky) = (self.known(x), self.known(y));
        if kx.tag.is_some_and(Self::identifies) || ky.tag.is_some_and(Self::identifies) {
            let (a, b) = (self.word(x), self.word(y));
            let same = self.b.ins().icmp(IntCC::Equal, a, b);
            self.b.ins().jump(done, &[BlockArg::Value(same)]);
            return (done, false);
        }
        let text = Some(tag(ValueTag::STRING));
        if kx.tag == text || ky.tag == text {
            // Only a string is the same as one.
            let (a, b) = (self.word(x), self.word(y));
            self.answer_if_same(a, b, done);
            let other = if ky.tag == text { a } else { b };
            if kx.tag != ky.tag {
                let is = self.is_tag(other, ValueTag::STRING);
                let (no, next) = (self.b.ins().iconst(I8, 0), self.block());
                self.b.ins().brif(is, next, &[], done, &[BlockArg::Value(no)]);
                self.b.switch_to_block(next);
            }
            self.answer_texts(a, b, done);
            return (done, false);
        }
        let (a, b) = (self.float(x), self.float(y));
        if kx.number || ky.number {
            // Words that are no numbers are NaN, and that is the same as nothing.
            let same = self.b.ins().fcmp(FloatCC::Equal, a, b);
            self.b.ins().jump(done, &[BlockArg::Value(same)]);
            return (done, false);
        }
        let (a_word, b_word) = (self.word(x), self.word(y));
        let is = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, a_word, ValueBits::BOXED_MIN.cast_signed());
        let (number, boxed) = (self.block(), self.block());
        self.b.ins().brif(is, number, &[], boxed, &[]);
        self.b.switch_to_block(number);
        let same = self.b.ins().fcmp(FloatCC::Equal, a, b);
        self.b.ins().jump(done, &[BlockArg::Value(same)]);
        self.b.switch_to_block(boxed);
        self.answer_if_same(a_word, b_word, done);
        // Strings and BigInts can be the same with other words.
        let string = (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed();
        let (text_a, text_b) = (self.b.ins().bxor_imm_s(a_word, string), self.b.ins().bxor_imm_s(b_word, string));
        let is = self.is_address(text_a);
        let (text, other, texts, ask) = (self.block(), self.block(), self.block(), self.cold());
        self.b.ins().brif(is, text, &[], other, &[]);
        self.b.switch_to_block(other);
        let simple = self.simple(a_word);
        let no = self.b.ins().iconst(I8, 0);
        self.b.ins().brif(simple, done, &[BlockArg::Value(no)], ask, &[]);
        self.b.switch_to_block(text);
        let is = self.is_address(text_b);
        let no = self.b.ins().iconst(I8, 0);
        self.b.ins().brif(is, texts, &[], done, &[BlockArg::Value(no)]);
        self.b.switch_to_block(texts);
        self.answer_texts(a_word, b_word, done);
        self.b.switch_to_block(ask);
        (done, true)
    }

    fn is_tag(&mut self, word: Value, t: u8) -> Value {
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        self.b.ins().icmp_imm_s(IntCC::Equal, kind, tag(t).cast_signed())
    }

    fn both(&mut self, a: Value, b: Value, t: u8) -> Value {
        let (a, b) = (self.is_tag(a, t), self.is_tag(b, t));
        self.b.ins().band(a, b)
    }

    /// Goes to `done` with the answer yes if the words are the same.
    fn answer_if_same(&mut self, a: Value, b: Value, done: Block) {
        let same = self.b.ins().icmp(IntCC::Equal, a, b);
        let (yes, next) = (self.b.ins().iconst(I8, 1), self.block());
        self.b.ins().brif(same, done, &[BlockArg::Value(yes)], next, &[]);
        self.b.switch_to_block(next);
    }

    /// Goes to `done` with whether two strings have the same text.
    fn answer_texts(&mut self, a: Value, b: Value, done: Block) {
        let string = (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed();
        let (a, b) = (self.b.ins().bxor_imm_s(a, string), self.b.ins().bxor_imm_s(b, string));
        let (units_a, units_b) = (self.load(I32, a, Layout::STR_UNITS), self.load(I32, b, Layout::STR_UNITS));
        let as_long = self.b.ins().icmp(IntCC::Equal, units_a, units_b);
        let (no, next) = (self.b.ins().iconst(I8, 0), self.block());
        self.b.ins().brif(as_long, next, &[], done, &[BlockArg::Value(no)]);
        self.b.switch_to_block(next);
        // Most that are compared differ in the first byte already. That of a part is elsewhere.
        let (whole_a, whole_b) = (self.load(I64, a, Layout::STR_WHOLE), self.load(I64, b, Layout::STR_WHOLE));
        let part = self.b.ins().bor(whole_a, whole_b);
        let (look, some, ask) = (self.block(), self.block(), self.block());
        self.b.ins().brif(part, ask, &[], some, &[]);
        self.b.switch_to_block(some);
        self.b.ins().brif(units_a, look, &[], ask, &[]);
        self.b.switch_to_block(look);
        let (first_a, first_b) = (self.load(I8, a, Layout::STR_BYTES), self.load(I8, b, Layout::STR_BYTES));
        let differ = self.b.ins().icmp(IntCC::NotEqual, first_a, first_b);
        self.b.ins().brif(differ, done, &[BlockArg::Value(no)], ask, &[]);
        self.b.switch_to_block(ask);
        let helper = self.helper(Helpers::SAME_TEXT);
        let call = self.b.ins().call_indirect(self.same_text, helper, &[a, b]);
        let same = self.b.inst_results(call)[0];
        let same = self.b.ins().ireduce(I8, same);
        self.b.ins().jump(done, &[BlockArg::Value(same)]);
    }

    /// `==` of two registers, to `d`.
    fn loosely_equal(&mut self, op: Op, d: usize, x: usize, y: usize) {
        let nullish = [tag(ValueTag::UNDEFINED), tag(ValueTag::NULL)].map(Some);
        for (known, other) in [(x, y), (y, x)] {
            if nullish.contains(&self.known(known).tag) {
                let word = self.word(other);
                let truth = self.nullish(word);
                return self.put_truth(d, truth);
            }
        }
        let done = self.block();
        let out = self.b.append_block_param(done, I8);
        let (a, b) = (self.float(x), self.float(y));
        let same = self.b.ins().fcmp(FloatCC::Equal, a, b);
        let ordered = self.b.ins().fcmp(FloatCC::Ordered, a, b);
        let (a, b) = (self.word(x), self.word(y));
        let (boxed, ask, after) = (self.block(), self.cold(), self.block());
        let result = self.b.append_block_param(after, I8);
        self.b.ins().brif(ordered, done, &[BlockArg::Value(same)], boxed, &[]);
        self.b.switch_to_block(boxed);
        let nan = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, a, ValueBits::BOXED_MIN.cast_signed());
        let next = self.block();
        self.b.ins().brif(nan, ask, &[], next, &[]);
        self.b.switch_to_block(next);
        self.answer_if_same(a, b, done);
        let (texts, next) = (self.block(), self.block());
        let both = self.both(a, b, ValueTag::STRING);
        self.b.ins().brif(both, texts, &[], next, &[]);
        self.b.switch_to_block(texts);
        self.answer_texts(a, b, done);
        self.b.switch_to_block(next);
        let (null_a, null_b) = (self.nullish(a), self.nullish(b));
        let (either, both) = (self.b.ins().bor(null_a, null_b), self.b.ins().band(null_a, null_b));
        let next = self.block();
        self.b.ins().brif(either, done, &[BlockArg::Value(both)], next, &[]);
        self.b.switch_to_block(next);
        let objects = self.both(a, b, ValueTag::OBJECT);
        let no = self.b.ins().iconst(I8, 0);
        self.b.ins().brif(objects, done, &[BlockArg::Value(no)], ask, &[]);
        let found = self.cold();
        let word = self.b.append_block_param(found, I64);
        let ask = self.by_executor(Helpers::LOOSELY, [x, y], ask, found);
        self.b.switch_to_block(found);
        let truth = self.b.ins().ireduce(I8, word);
        let truth = self.b.ins().band_imm_s(truth, 1);
        self.b.ins().jump(done, &[BlockArg::Value(truth)]);
        self.b.switch_to_block(ask);
        if self.back_after(op) {
            let word = self.load(I64, self.window, d * 8);
            let truth = self.b.ins().ireduce(I8, word);
            self.b.ins().jump(after, &[BlockArg::Value(truth)]);
        }
        self.b.switch_to_block(done);
        self.put_truth(d, out);
        self.b.ins().jump(after, &[BlockArg::Value(out)]);
        self.b.switch_to_block(after);
        self.known.insert(d, Known { truth: Some(result), tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
    }

    /// Whether `word` is a value that only the same word is the same as.
    fn simple(&mut self, word: Value) -> Value {
        let mask = (0..16u64).filter(|t| Self::identifies(tag(0) + t)).fold(0i64, |m, t| m | 1 << t);
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        let kind = self.b.ins().iadd_imm_s(kind, -tag(0).cast_signed());
        let known = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, kind, 16);
        let mask = self.b.ins().iconst(I64, mask);
        let bit = self.b.ins().ushr(mask, kind);
        let bit = self.b.ins().ireduce(I8, bit);
        self.b.ins().band(known, bit)
    }

    fn equal(&mut self, op: Op, d: usize, x: usize, y: usize, want: bool) {
        let (done, asks) = self.same(x, y);
        let after = self.block();
        let out = self.b.append_block_param(after, I8);
        if asks && self.back_after(op) {
            let word = self.load(I64, self.window, d * 8);
            let truth = self.b.ins().ireduce(I8, word);
            self.b.ins().jump(after, &[BlockArg::Value(truth)]);
        }
        self.b.switch_to_block(done);
        let same = self.b.block_params(done)[0];
        let truth = if want { same } else { self.b.ins().bxor_imm_s(same, 1) };
        self.put_truth(d, truth);
        self.b.ins().jump(after, &[BlockArg::Value(truth)]);
        self.b.switch_to_block(after);
        self.known.insert(d, Known { truth: Some(out), tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
    }

    fn equal_branch(&mut self, op: Op, x: usize, y: usize, want: bool, to: usize) -> Option<()> {
        let (done, asks) = self.same(x, y);
        let (target, next) = (self.toward(to)?, self.block());
        if asks {
            self.step_branch(op, to, next)?;
        }
        self.b.switch_to_block(done);
        let same = self.b.block_params(done)[0];
        let (yes, no) = if want { (target, next) } else { (next, target) };
        self.b.ins().brif(same, yes, &[], no, &[]);
        self.b.switch_to_block(next);
        Some(())
    }

    /// Goes to `yes` or `no` by the truth of register `r`. In the current block the interpreter is to find out, if this is true.
    fn truth(&mut self, r: usize, yes: Block, no: Block) -> bool {
        let known = self.known(r);
        if let Some(truth) = known.truth {
            self.b.ins().brif(truth, yes, &[], no, &[]);
            return false;
        }
        if known.number {
            let float = self.float(r);
            let zero = self.b.ins().f64const(0.0);
            let truth = self.b.ins().fcmp(FloatCC::OrderedNotEqual, float, zero);
            self.b.ins().brif(truth, yes, &[], no, &[]);
            return false;
        }
        let word = self.word(r);
        if known.tag == Some(tag(ValueTag::BOOL)) {
            const { assert!(ValueBits::TRUE & 1 == 1 && ValueBits::FALSE & 1 == 0) };
            let truth = self.b.ins().band_imm_s(word, 1);
            self.b.ins().brif(truth, yes, &[], no, &[]);
            return false;
        }
        if known.tag == Some(tag(ValueTag::OBJECT)) {
            self.b.ins().jump(yes, &[]);
            return false;
        }
        let truth = self.b.ins().bxor_imm_s(word, ValueBits::FALSE.cast_signed());
        let boolean = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, truth, 2);
        let (is, other) = (self.block(), self.block());
        self.b.ins().brif(boolean, is, &[], other, &[]);
        self.b.switch_to_block(is);
        self.b.ins().brif(truth, yes, &[], no, &[]);
        self.b.switch_to_block(other);
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        let object = self.b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::OBJECT).cast_signed());
        let other = self.block();
        self.b.ins().brif(object, yes, &[], other, &[]);
        self.b.switch_to_block(other);
        let nullish = self.nullish(word);
        let other = self.cold();
        self.b.ins().brif(nullish, no, &[], other, &[]);
        self.b.switch_to_block(other);
        let (text, other) = (self.block(), self.block());
        let is = self.is_tag(word, ValueTag::STRING);
        self.b.ins().brif(is, text, &[], other, &[]);
        self.b.switch_to_block(text);
        let string = self.b.ins().bxor_imm_s(word, (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed());
        let units = self.load(I32, string, Layout::STR_UNITS);
        self.b.ins().brif(units, yes, &[], no, &[]);
        self.b.switch_to_block(other);
        let (number, ask) = (self.block(), self.block());
        let is = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, ValueBits::BOXED_MIN.cast_signed());
        let other = self.cold();
        self.b.ins().brif(is, number, &[], other, &[]);
        self.b.switch_to_block(other);
        let is = self.is_tag(word, ValueTag::SYMBOL);
        self.b.ins().brif(is, yes, &[], ask, &[]);
        self.b.switch_to_block(number);
        let float = self.b.ins().bitcast(F64, MemFlagsData::new(), word);
        let zero = self.b.ins().f64const(0.0);
        let truth = self.b.ins().fcmp(FloatCC::OrderedNotEqual, float, zero);
        self.b.ins().brif(truth, yes, &[], no, &[]);
        self.b.switch_to_block(ask);
        true
    }

    /// Whether it is `== null`.
    fn nullish(&mut self, word: Value) -> Value {
        const { assert!(ValueTag::NULL == ValueTag::UNDEFINED + 1) };
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        let kind = self.b.ins().iadd_imm_s(kind, -tag(ValueTag::UNDEFINED).cast_signed());
        self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, kind, 2)
    }

    fn truth_branch(&mut self, op: Op, r: usize, want: bool, to: usize) -> Option<()> {
        let bool = self.known(r).tag == Some(tag(ValueTag::BOOL));
        // What it is then on each of the two ways.
        let then = |truth: bool| Known::constant(if truth { ValueBits::TRUE } else { ValueBits::FALSE });
        if bool {
            if let Some(bits) = self.known(r).constant {
                return if (bits == ValueBits::TRUE) == want { self.goto(to).map(|()| self.never()) } else { Some(()) };
            }
            if self.known(r).truth.is_none() {
                self.word(r);
            }
        }
        let known = self.known(r);
        if bool {
            self.known.insert(r, then(want));
        }
        let (target, next) = (self.toward(to)?, self.block());
        self.known.insert(r, known);
        let (yes, no) = if want { (target, next) } else { (next, target) };
        if self.truth(r, yes, no) {
            self.step_branch(op, to, next)?;
        }
        self.b.switch_to_block(next);
        if bool {
            self.known.insert(r, then(!want));
        }
        Some(())
    }

    fn truth_value(&mut self, op: Op, d: usize, r: usize, want: bool) {
        let (yes, no, done) = (self.block(), self.block(), self.block());
        let out = self.b.append_block_param(done, I8);
        if self.truth(r, yes, no) && self.back_after(op) {
            let word = self.load(I64, self.window, d * 8);
            let truth = self.b.ins().ireduce(I8, word);
            self.b.ins().jump(done, &[BlockArg::Value(truth)]);
        }
        for (block, truth) in [(yes, want), (no, !want)] {
            self.b.switch_to_block(block);
            let word = self.bits(if truth { ValueBits::TRUE } else { ValueBits::FALSE });
            self.store(word, self.window, d * 8);
            let truth = self.b.ins().iconst(I8, i64::from(truth));
            self.b.ins().jump(done, &[BlockArg::Value(truth)]);
        }
        self.b.switch_to_block(done);
        self.known.insert(d, Known { truth: Some(out), tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
    }

    // ---- objects ----

    /// The address of the object of kind `t` in register `r`, and whether there is one, unless that is known.
    fn address(&mut self, r: usize, t: u8) -> (Value, Option<Value>) {
        let word = self.word(r);
        if t == ValueTag::OBJECT
            && let Some(address) = self.seen(r).address
        {
            self.prove(|s| {
                let own = s.b.ins().bxor_imm_s(word, (tag(t) << ValueBits::TAG_SHIFT).cast_signed());
                s.b.ins().icmp(IntCC::Equal, own, address)
            });
            return (address, None);
        }
        let address = self.b.ins().bxor_imm_s(word, (tag(t) << ValueBits::TAG_SHIFT).cast_signed());
        if self.known(r).tag == Some(tag(t)) {
            self.prove(|s| s.is_address(address));
            return (address, None);
        }
        (address, Some(self.is_address(address)))
    }

    /// Of a debug build: ends the program if `cond`, which the code goes by without a check, is not so.
    fn prove(&mut self, cond: impl FnOnce(&mut Self) -> Value) {
        if cfg!(debug_assertions) {
            let cond = cond(self);
            self.b.ins().trapz(cond, TrapCode::unwrap_user(1));
        }
    }

    /// Whether nothing is in the upper bits: a word without its tag is an address then.
    fn is_address(&mut self, word: Value) -> Value {
        self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, 1 << ValueBits::TAG_SHIFT)
    }

    /// A pointer of the heap's without what it keeps in the upper bits.
    fn pointer(&mut self, word: Value) -> Value {
        self.b.ins().band_imm_s(word, (1 << 48) - 1)
    }

    /// A block that is as likely to run as the current one.
    fn more(&mut self) -> Block {
        if self.is_cold() { self.cold() } else { self.block() }
    }

    /// Goes on in a new block if `cond`, else to `other`.
    fn need(&mut self, cond: Value, other: Block) {
        let next = if self.is_cold() { self.cold() } else { self.block() };
        self.b.ins().brif(cond, next, &[], other, &[]);
        self.b.switch_to_block(next);
    }

    /// A pointer of the heap's, without what it keeps in the upper bits; goes to `other` if there is none.
    fn reference(&mut self, base: Value, offset: usize, other: Block) -> Value {
        let word = self.load(I64, base, offset);
        // The upper bits are only set if there is one.
        let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, 0);
        self.need(some, other);
        let there = self.pointer(word);
        if offset == Layout::OBJECT_CALL { self.likely_beside(base, there) } else { there }
    }

    /// `there`, which most often is right after the object: what is read from it then need not wait for the object.
    fn likely_beside(&mut self, object: Value, there: Value) -> Value {
        let beside = self.b.ins().iadd_imm_s(object, Layout::BESIDE);
        let (at, elsewhere) = (self.block(), self.cold());
        let to = self.b.append_block_param(at, I64);
        let is = self.b.ins().icmp(IntCC::Equal, there, beside);
        self.b.ins().brif(is, at, &[BlockArg::Value(beside)], elsewhere, &[]);
        self.b.switch_to_block(elsewhere);
        self.b.ins().jump(at, &[BlockArg::Value(there)]);
        self.b.switch_to_block(at);
        to
    }

    /// Goes to `other` if `object`, which has no shape, has its properties in a dictionary.
    fn no_dict(&mut self, object: Value, other: Block) {
        let first = self.load(I64, object, Layout::OBJECT_INLINE);
        let none = self.b.ins().icmp_imm_s(IntCC::NotEqual, first, Layout::DICT.cast_signed());
        self.need(none, other);
    }

    /// Whether the object's class has this bit; goes to `other` if not.
    fn class(&mut self, object: Value, bit: u8, other: Block) {
        let class = self.load(I8, object, Layout::OBJECT_CLASS);
        let is = self.b.ins().band_imm_s(class, i64::from(bit));
        self.need(is, other);
    }

    /// Goes to `other` if `object` is no array, or is one with elements that cannot be changed and they are to be.
    fn list(&mut self, object: Value, to: Use, other: Block) {
        if to != Use::Write {
            return self.class(object, Layout::OBJECT_ARRAY_BIT, other);
        }
        // The flags are next to the class.
        let both = self.load(I16, object, Layout::OBJECT_CLASS);
        let both = self.b.ins().band_imm_s(both, i64::from(u16::from_ne_bytes([Layout::OBJECT_ARRAY_BIT, Layout::ARRAY_FROZEN]).cast_signed()));
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, both, i64::from(u16::from_ne_bytes([Layout::OBJECT_ARRAY_BIT, 0])));
        self.need(is, other);
    }

    /// Goes to `list` if the object at the address `object` is a plain array.
    fn unless_list(&mut self, object: Value, list: Block) {
        let class = self.load(I8, object, Layout::OBJECT_CLASS);
        let is = self.b.ins().band_imm_s(class, i64::from(Layout::OBJECT_ARRAY_BIT));
        let not = self.b.ins().icmp_imm_s(IntCC::Equal, is, 0);
        self.need(not, list);
    }

    /// The address of the object in register `x`, which has the shape of `shapes` and its properties where those of an ordinary one are; goes to `other` if not.
    fn receiver(&mut self, x: usize, shapes: &Shapes, other: Block) -> Value {
        let own = shapes.own;
        let word = self.word(x);
        let seen = self.seen(x);
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        if seen.shape != Some(own) {
            self.is_shaped(object, own, other);
        } else {
            self.prove(|s| {
                let (shape, want) = (s.load(I64, object, Layout::OBJECT_SHAPE), s.bits(own as u64));
                s.b.ins().icmp(IntCC::Equal, shape, want)
            });
        }
        self.learn(word, shapes, own);
        if self.sticks() {
            self.seen.entry(word).or_default().address = Some(object);
        }
        object
    }

    /// Goes to `other` if `object` does not have the shape `want`, one that the function keeps.
    fn is_shaped(&mut self, object: Value, want: usize, other: Block) {
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        let want = self.bits(want as u64);
        let same = self.b.ins().icmp(IntCC::Equal, shape, want);
        self.need(same, other);
    }

    /// As [`Self::find`] for an instruction that finds objects of a few shapes.
    fn find_among(&mut self, x: usize, ask: Block) -> Value {
        let source = self.source;
        let word = self.word(x);
        let (other, found) = (self.cold(), self.block());
        let out = self.b.append_block_param(found, I64);
        let cases = source.cases(self.pc);
        if cases.iter().any(|case| !matches!(case.what, What::Own { .. })) {
            // Before the ways part: what comes after them all takes it to be done.
            self.renew();
        }
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        let mut kinds: Vec<(What, Block)> = Vec::new();
        for (i, case) in cases.iter().enumerate() {
            let block = match kinds.iter().find(|(what, _)| *what == case.what) {
                Some(&(_, block)) => block,
                None => {
                    let block = self.block();
                    kinds.push((case.what, block));
                    block
                }
            };
            let want = self.bits(case.own as u64);
            let is = self.b.ins().icmp(IntCC::Equal, shape, want);
            let next = if i + 1 == cases.len() { other } else { self.block() };
            self.b.ins().brif(is, block, &[], next, &[]);
            self.b.switch_to_block(next);
        }
        let current = self.current;
        for (what, block) in kinds {
            self.b.switch_to_block(block);
            let word = self.case(object, what, other);
            self.b.ins().jump(found, &[BlockArg::Value(word)]);
        }
        self.current = current;
        self.b.switch_to_block(other);
        if (self.inner.is_none() || self.frames) && self.is_plain_after() && !self.seen(x).plain && self.next_use(x).is_some() {
            self.has_tag(word, ValueTag::OBJECT, ask);
        }
        let word = self.find_or(word, ask);
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        out
    }

    /// What `object`, which has the shape for that, has for the instruction; goes to `other` if it does not know.
    fn case(&mut self, object: Value, what: What, other: Block) -> Value {
        let (at, data) = match what {
            What::Own { slot, data, leaf } => (self.place_in(object, slot, leaf, other), data),
            What::Above { reach, data } => (Some(self.reach(reach)), data),
            What::Absent { reach } => {
                let none = self.reach(reach);
                self.need(none, other);
                return self.bits(ValueBits::UNDEFINED);
            }
            What::Given { reach, gives, given } => {
                let there = self.reach(reach);
                self.need(there, other);
                match gives {
                    Gives::Own { slot } => (self.place_in(object, usize::from(slot), given, other), given),
                    Gives::Context { .. } => (Some(there), false),
                }
            }
        };
        let Some(at) = at else {
            self.b.ins().jump(other, &[]);
            let never = self.cold();
            self.b.switch_to_block(never);
            return self.bits(0);
        };
        let word = self.load(I64, at, 0);
        if self.raw && !matches!(what, What::Given { .. }) {
            return word;
        }
        if !data {
            self.data(word, other);
        }
        let nothing = match what {
            What::Above { .. } if data => Reaches::NOTHING,
            What::Given { gives: Gives::Context { .. }, .. } => ValueBits::UNINIT,
            _ => return word,
        };
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, nothing.cast_signed());
        self.need(there, other);
        word
    }

    /// Has what is in [`Reaches`] be up to date.
    fn renew(&mut self) {
        let table = self.bits(self.reaches as u64);
        if self.current {
            self.prove(|s| s.load(I64, table, 0));
        }
        if !self.current {
            let same = self.load(I64, table, 0);
            let (renew, next) = (self.cold(), self.more());
            self.b.ins().brif(same, next, &[], renew, &[]);
            self.b.switch_to_block(renew);
            let helper = self.helper(Helpers::REACH);
            let none = self.b.ins().iconst(I32, 0);
            self.native(self.find, helper, none, Some(table));
            self.b.ins().jump(next, &[]);
            self.b.switch_to_block(next);
            self.current = true;
        }
    }

    /// What [`Reaches`] has at `at`.
    fn reach(&mut self, at: usize) -> Value {
        self.renew();
        let table = self.bits(self.reaches as u64);
        self.load(I64, table, at * 8)
    }

    /// The last of the prototypes of `object`, if all have the shapes of `chain`; goes to `other` if not.
    fn above(&mut self, object: Value, chain: &[usize], other: Block) -> Value {
        let mut holder = object;
        for &shape in chain {
            holder = self.reference(holder, Layout::OBJECT_PROTO, other);
            self.is_shaped(holder, shape, other);
        }
        holder
    }

    /// Where property `slot` of `holder` is, which has a shape by which `leaf` is known: see [`Shapes::leaf`].
    fn place_in(&mut self, holder: Value, slot: usize, leaf: bool, other: Block) -> Option<Value> {
        if let (Some(cell), true) = (slot.checked_sub(Layout::INLINE_PROPS), leaf) {
            let store = self.load(I64, holder, Layout::OBJECT_STORE);
            let store = self.pointer(store);
            return Some(self.b.ins().iadd_imm_s(store, i64::try_from(Layout::STORE_CELLS + cell * Layout::CELL).ok()?));
        }
        self.place(holder, slot, other)
    }

    /// Where the property that the instruction found the last time is in the object of register `x` or a prototype of
    /// it, or goes to `other`.
    fn property(&mut self, x: usize, other: Block) -> Option<Value> {
        // The place is one that the code has in it, if there was one.
        let (above, slot, bare, text) = match self.source.hint(self.pc) {
            Hint::Found { above, slot, bare } => (above, Some(slot), bare, false),
            Hint::Text { slot } => (0, Some(slot), false, true),
            // Then it is likely to be one of the object's own when it does.
            Hint::None | Hint::Accessor { .. } => (0, None, false, false),
            Hint::Export | Hint::Length | Hint::Reads | Hint::Given { .. } | Hint::Adds { .. } => return None,
        };
        if above > ABOVE {
            return None;
        }
        if let (Some(shapes), Hint::Found { slot, .. }) = (self.source.shapes(self.pc), self.source.hint(self.pc)) {
            let object = self.receiver(x, shapes, other);
            if shapes.reach > 0 {
                return Some(self.reach(shapes.reach));
            }
            let holder = self.above(object, &shapes.chain, other);
            // The object itself has its store in one place for as long as its shape is known.
            if let (Some(cell), true, true) = ((slot as usize).checked_sub(Layout::INLINE_PROPS), shapes.leaf && shapes.chain.is_empty(), self.sticks()) {
                let store = match self.seen(x).store {
                    Some(store) => {
                        self.prove(|s| {
                            let own = s.load(I64, object, Layout::OBJECT_STORE);
                            let own = s.pointer(own);
                            s.b.ins().icmp(IntCC::Equal, own, store)
                        });
                        store
                    }
                    None => {
                        let store = self.load(I64, object, Layout::OBJECT_STORE);
                        let store = self.pointer(store);
                        let word = self.word(x);
                        self.seen.entry(word).or_default().store = Some(store);
                        store
                    }
                };
                return Some(self.b.ins().iadd_imm_s(store, i64::try_from(Layout::STORE_CELLS + cell * Layout::CELL).ok()?));
            }
            return self.place_in(holder, slot as usize, shapes.leaf, other);
        }
        let at = self.source.cache(self.pc)? as usize * CacheLayout::PROPERTY;
        let (mut object, is) = self.address(x, if text { ValueTag::STRING } else { ValueTag::OBJECT });
        if let Some(is) = is {
            self.need(is, other);
        }
        if text {
            let place = self.of_context(I64, MachineCtx::TEXT);
            object = self.reference(place, 0, other);
        }
        let caches = self.caches();
        let place = self.load(I64, caches, at + CacheLayout::PROPERTY_SLOT);
        // Whatever is in the cache then, there is a shape.
        let full = CacheLayout::place(slot.unwrap_or(0), above, text).cast_signed();
        let index = match slot {
            Some(_) => {
                let same = self.b.ins().icmp_imm_s(IntCC::Equal, place, full);
                self.need(same, other);
                None
            }
            None => Some(self.b.ins().bxor_imm_s(place, full)),
        };
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        let want = self.load(I64, caches, at + CacheLayout::PROPERTY_SHAPE);
        if bare {
            let still = self.b.ins().icmp_imm_s(IntCC::Equal, want, CacheLayout::BARE);
            self.need(still, other);
            let none = self.b.ins().icmp_imm_s(IntCC::Equal, shape, 0);
            self.need(none, other);
            self.no_dict(object, other);
        } else {
            let same = self.b.ins().icmp(IntCC::Equal, shape, want);
            self.need(same, other);
        }
        if !self.seen(x).plain {
            self.class(object, Layout::OBJECT_PLAIN_BIT, other);
        } else {
            self.prove(|s| {
                let class = s.load(I8, object, Layout::OBJECT_CLASS);
                s.b.ins().band_imm_s(class, i64::from(Layout::OBJECT_PLAIN_BIT))
            });
        }
        let mut holder = object;
        if above > 0 {
            let far = self.load(I64, caches, at + CacheLayout::PROPERTY_FAR);
            holder = self.holder(object, far, above, other);
        }
        let Some(index) = index else { return self.place(holder, slot? as usize, other) };
        let near = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, index, i64::try_from(Layout::INLINE_PROPS).ok()?);
        let (inside, outside, done) = (self.block(), self.block(), self.block());
        let out = self.b.append_block_param(done, I64);
        self.b.ins().brif(near, inside, &[], outside, &[]);
        self.b.switch_to_block(inside);
        let at = self.cell(holder, index, Layout::OBJECT_INLINE)?;
        self.b.ins().jump(done, &[BlockArg::Value(at)]);
        self.b.switch_to_block(outside);
        let place = self.b.ins().iadd_imm_s(index, -i64::try_from(Layout::INLINE_PROPS).ok()?);
        let near = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, place, i64::try_from(Layout::PROPERTY_CELLS).ok()?);
        self.need(near, other);
        let store = self.store_of(holder, other);
        let at = self.cell(store, place, Layout::STORE_CELLS)?;
        self.b.ins().jump(done, &[BlockArg::Value(at)]);
        self.b.switch_to_block(done);
        Some(out)
    }

    /// The prototype so many steps `above` the object, if all have the shapes that are kept at `far`; goes to `other` if not.
    fn holder(&mut self, object: Value, far: Value, above: u8, other: Block) -> Value {
        let mut holder = object;
        for level in 0..usize::from(above) {
            holder = self.reference(holder, Layout::OBJECT_PROTO, other);
            let shape = self.load(I64, holder, Layout::OBJECT_SHAPE);
            let want = self.load(I64, far, CacheLayout::FAR_CHAIN + level * 8);
            let same = self.b.ins().icmp(IntCC::Equal, shape, want);
            // One without properties has no shape, and the cache has a word for that.
            let (empty, right) = (self.cold(), self.block());
            self.b.ins().brif(same, right, &[], empty, &[]);
            self.b.switch_to_block(empty);
            self.no_dict(holder, other);
            let want = self.b.ins().bxor_imm_s(want, CacheLayout::BARE);
            let off = self.b.ins().bor(shape, want);
            let same = self.b.ins().icmp_imm_s(IntCC::Equal, off, 0);
            self.need(same, other);
            self.b.ins().jump(right, &[]);
            self.b.switch_to_block(right);
            self.class(holder, Layout::OBJECT_PLAIN_BIT, other);
        }
        holder
    }

    /// Where property `slot` of `holder` is.
    fn place(&mut self, holder: Value, slot: usize, other: Block) -> Option<Value> {
        let (base, offset) = match slot.checked_sub(Layout::INLINE_PROPS) {
            None => (holder, Layout::OBJECT_INLINE + slot * Layout::CELL),
            Some(place) if place < Layout::PROPERTY_CELLS => (self.store_of(holder, other), Layout::STORE_CELLS + place * Layout::CELL),
            Some(_) => return None,
        };
        Some(self.b.ins().iadd_imm_s(base, i64::try_from(offset).ok()?))
    }

    /// The getter of the accessor at `place`; goes to `other` if there is none.
    fn getter_at(&mut self, place: Value, other: Block) -> Value {
        self.half_at(place, Layout::ACCESSOR_GET, other)
    }

    /// The getter or setter of the accessor at `place`, which is at `half` in it; goes to `other` if there is none.
    fn half_at(&mut self, place: Value, half: usize, other: Block) -> Value {
        let word = self.load(I64, place, 0);
        let pair = self.b.ins().bxor_imm_s(word, (tag(ValueTag::ACCESSOR) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(pair);
        self.need(is, other);
        self.reference(pair, half, other)
    }

    /// The instructions of the getter, or with a value `given` the setter, that the instruction at hand called before, for register `x` with the window at
    /// `win`, if they can be here: then what comes next is for any other. What it returns goes to register `d`.
    fn merge_getter(&mut self, d: usize, x: usize, win: usize, given: Option<usize>) -> Option<()> {
        let Some(&(_, Merged { called: Called { source, .. }, .. })) = self.merged.get(&(self.which, self.pc)).and_then(|all| all.first()) else { return Some(()) };
        let Hint::Accessor { above: above @ 0..=ABOVE, slot } = self.source.hint(self.pc) else { return Some(()) };
        // There is no register for the value of a setter without a parameter.
        if given.is_some() && source.code.params == 0 {
            return Some(());
        }
        let argc = usize::from(given.is_some());
        let given = given.map(|r| (self.word(r), self.known(r)));
        let registers = usize::from(source.code.registers).max(2 + usize::from(source.code.params));
        if !self.fits(win + registers) {
            return Some(());
        }
        let other = self.cold();
        let before = self.state();
        let word = self.word(x);
        let at = self.source.cache(self.pc)? as usize * CacheLayout::PROPERTY;
        let shapes = self.source.shapes(self.pc);
        if let Some(shapes) = shapes
            && shapes.reach > 0
        {
            self.receiver(x, shapes, other);
            let getter = self.reach(shapes.reach);
            self.put(win, getter, Known { word: Some(getter), ..Known::default() });
            self.put(win + 1, word, Known { word: Some(word), tag: Some(tag(ValueTag::OBJECT)), ..Known::default() });
            if let Some((word, known)) = given {
                self.put(win + 2, word, Known { word: Some(word), ..known });
            }
            self.merge(win, argc, d)?;
            self.b.ins().jump(other, &[]);
            self.b.switch_to_block(other);
            self.restore(before);
            return Some(());
        }
        let holder = if let Some(shapes) = shapes {
            let object = self.receiver(x, shapes, other);
            self.above(object, &shapes.chain, other)
        } else {
            let (object, is) = self.address(x, ValueTag::OBJECT);
            if let Some(is) = is {
                self.need(is, other);
            }
            let caches = self.caches();
            let far = self.load(I64, caches, at + CacheLayout::PROPERTY_FAR);
            let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, far, 0);
            self.need(some, other);
            let place = self.load(I64, caches, at + CacheLayout::PROPERTY_SLOT);
            let same = self.b.ins().icmp_imm_s(IntCC::Equal, place, CacheLayout::place_of_accessor(slot, above).cast_signed());
            self.need(same, other);
            let (shape, want) = (self.load(I64, object, Layout::OBJECT_SHAPE), self.load(I64, far, CacheLayout::FAR_ACCESSOR));
            let same = self.b.ins().icmp(IntCC::Equal, shape, want);
            self.need(same, other);
            self.class(object, Layout::OBJECT_PLAIN_BIT, other);
            self.holder(object, far, above, other)
        };
        let Some(place) = self.place_in(holder, slot as usize, shapes.is_some_and(|shapes| shapes.leaf), other) else {
            self.b.ins().jump(other, &[]);
            self.b.switch_to_block(other);
            self.restore(before);
            return Some(());
        };
        let half = if argc > 0 { Layout::ACCESSOR_SET } else { Layout::ACCESSOR_GET };
        let getter = self.half_at(place, half, other);
        let getter = self.b.ins().bxor_imm_s(getter, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        self.put(win, getter, Known { word: Some(getter), tag: Some(tag(ValueTag::OBJECT)), ..Known::default() });
        self.put(win + 1, word, Known { word: Some(word), tag: Some(tag(ValueTag::OBJECT)), ..Known::default() });
        if let Some((word, known)) = given {
            self.put(win + 2, word, Known { word: Some(word), ..known });
        }
        self.merge(win, argc, d)?;
        self.b.ins().jump(other, &[]);
        self.b.switch_to_block(other);
        self.restore(before);
        Some(())
    }

    /// Calls the getter that the instruction is for of the object in register `x`, which is `of` in the code, and puts what it gives in `ret`, which is `d`:
    /// looks for it among the [`Places`] first.
    fn call_getter(&mut self, d: usize, x: usize, of: u16, registers: u16, ret: u16) -> Option<()> {
        let (other, value, call, next) = (self.cold(), self.cold(), self.block(), self.block());
        let which = self.b.append_block_param(call, I32);
        let word = self.word(x);
        let win = self.first() + usize::from(registers);
        if let Some(tag) = self.tag_here() {
            let place = self.place_of(word, tag, Layout::OBJECT_PLAIN_BIT, true, other);
            let getter = self.getter_at(place, value);
            let getter = self.b.ins().bxor_imm_s(getter, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
            self.store(getter, self.window, win * 8);
            self.store(word, self.window, win * 8 + 8);
            let there = self.b.ins().iconst(I32, i64::from(u32::from(of) | Helpers::IN_PLACE));
            self.b.ins().jump(call, &[BlockArg::Value(there)]);
            self.b.switch_to_block(value);
            // Some of the objects may have a value there.
            let word = self.load(I64, place, 0);
            self.data(word, other);
            self.store(word, self.window, d * 8);
            self.b.ins().jump(next, &[]);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(other);
        let ask = self.b.ins().iconst(I32, i64::from(of));
        self.b.ins().jump(call, &[BlockArg::Value(ask)]);
        self.b.switch_to_block(call);
        let registers_ = self.b.ins().iconst(I32, i64::from(registers));
        self.call_of(MachineCtx::GETTER, which, registers_, registers, ret);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        self.find_window();
        self.forget_from(win, d);
        Some(())
    }

    /// Writes what is in register `d` to the property that the instruction is for of the object in register `x`, which is `of` in the code: has the setter
    /// called, if that is one, which returns to `ret`.
    fn call_setter(&mut self, d: usize, x: usize, of: u16, registers: u16, ret: u16) {
        let (other, done) = (self.cold(), self.block());
        let given = self.word(d);
        self.word(x);
        if let Some(tag) = self.tag_here().filter(|_| Layout::PLAIN_WRITES) {
            self.set_known(x, tag, Layout::OBJECT_PLAIN_BIT, true, given, done, other);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(other);
        let which = self.b.ins().iconst(I32, i64::from(of));
        let registers_ = self.b.ins().iconst(I32, i64::from(registers));
        self.call_of(MachineCtx::GETTER, which, registers_, registers, ret);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.find_window();
        let first = self.first();
        self.forget_from(first + usize::from(registers), first + usize::from(ret));
        self.forget_globals();
    }

    /// Whether instruction `pc`, of operation `op`, reads or writes properties of proxies that a register names.
    fn of_proxies(source: &Source, pc: usize, op: Op) -> bool {
        Layout::PLAIN_WRITES && matches!(op, Op::GetKeyed | Op::SetKeyed | Op::SetKeyedSloppy) && source.meets_proxies(pc)
    }

    /// As [`Self::call_getter`] for the property that register `y` names, if the object may be a proxy.
    fn get_of_proxy(&mut self, [d, x, y]: [usize; 3], of: u16, registers: u16, ret: u16) -> Option<()> {
        let (other, unknown, next) = (self.cold(), self.cold(), self.block());
        let object = self.word(x);
        self.word(y);
        let place = self.element(x, y, Use::Read, other)?;
        let word = self.load(I64, place, Layout::STORE_CELLS);
        self.store(word, self.window, d * 8);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(other);
        let tag = self.tag_of(y, unknown);
        let place = self.place_of(object, tag, Layout::OBJECT_ORDINARY_BIT, true, unknown);
        let word = self.load(I64, place, 0);
        self.data(word, unknown);
        self.store(word, self.window, d * 8);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(unknown);
        self.call_for_proxy(of, registers, ret);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        self.find_window();
        self.forget_from(self.first() + usize::from(registers), d);
        Some(())
    }

    /// As [`Self::call_setter`] for the property that register `y` names, if the object may be a proxy.
    fn set_of_proxy(&mut self, [d, x, y]: [usize; 3], of: u16, registers: u16, ret: u16) -> Option<()> {
        let (other, next) = (self.cold(), self.block());
        let word = self.word(d);
        self.word(x);
        self.word(y);
        let place = self.element(x, y, Use::Write, other)?;
        self.store(word, place, Layout::STORE_CELLS);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(other);
        self.call_for_proxy(of, registers, ret);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        self.find_window();
        let first = self.first();
        self.forget_from(first + usize::from(registers), first + usize::from(ret));
        self.forget_globals();
        Some(())
    }

    fn call_for_proxy(&mut self, of: u16, registers: u16, ret: u16) {
        let which = self.b.ins().iconst(I32, i64::from(of));
        let window = self.b.ins().iconst(I32, i64::from(registers));
        self.call_of(MachineCtx::GETTER, which, window, registers, ret);
    }

    /// Whether there is room for so many registers from the window's first, and two more for the call of a getter: see [`MachineCtx::MERGED`].
    fn fits(&self, registers: usize) -> bool {
        registers + 2 <= self.registers + MachineCtx::MERGED
    }

    /// What the getter returns that the instruction found the last time, if it is still the one that the object in register `x` leads to: see [`Hint::Given`].
    fn given(&mut self, x: usize, (above, slot, gives): (u8, u16, Gives), other: Block) -> Option<Value> {
        if above > ABOVE {
            return None;
        }
        let at = self.source.cache(self.pc)? as usize * CacheLayout::PROPERTY;
        let shapes = self.source.shapes(self.pc).filter(|shapes| shapes.code != 0);
        if let Some(shapes) = shapes.filter(|shapes| shapes.reach > 0) {
            let object = self.receiver(x, shapes, other);
            let found = self.reach(shapes.reach);
            let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, found, 0);
            self.need(some, other);
            let word = match gives {
                Gives::Own { slot } => {
                    let place = self.place_in(object, usize::from(slot), shapes.given, other)?;
                    let word = self.load(I64, place, 0);
                    if !shapes.given {
                        self.data(word, other);
                    }
                    word
                }
                Gives::Context { .. } => {
                    let word = self.load(I64, found, 0);
                    self.data(word, other);
                    let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                    self.need(there, other);
                    word
                }
            };
            return Some(word);
        }
        let (object, holder, want) = if let Some(shapes) = shapes {
            let object = self.receiver(x, shapes, other);
            let holder = self.above(object, &shapes.chain, other);
            (object, holder, self.bits(shapes.code as u64))
        } else {
            let (object, is) = self.address(x, ValueTag::OBJECT);
            if let Some(is) = is {
                self.need(is, other);
            }
            let caches = self.caches();
            let far = self.load(I64, caches, at + CacheLayout::PROPERTY_FAR);
            let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, far, 0);
            self.need(some, other);
            let kept = self.load(I64, far, CacheLayout::FAR_GIVEN);
            let same = self.b.ins().icmp_imm_s(IntCC::Equal, kept, CacheLayout::given(above, slot, gives).cast_signed());
            self.need(same, other);
            let (shape, want) = (self.load(I64, object, Layout::OBJECT_SHAPE), self.load(I64, far, CacheLayout::FAR_ACCESSOR));
            let same = self.b.ins().icmp(IntCC::Equal, shape, want);
            self.need(same, other);
            self.class(object, Layout::OBJECT_PLAIN_BIT, other);
            let holder = self.holder(object, far, above, other);
            (object, holder, self.load(I64, far, CacheLayout::FAR_CODE))
        };
        let place = self.place_in(holder, usize::from(slot), shapes.is_some_and(|shapes| shapes.leaf), other)?;
        let getter = self.getter_at(place, other);
        let call = self.reference(getter, Layout::OBJECT_CALL, other);
        let kind = self.load(I8, call, 0);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_CLOSURE_TAG));
        self.need(is, other);
        let code = self.load(I64, call, Layout::FAST_CLOSURE + Layout::CLOSURE_CODE);
        let same = self.b.ins().icmp(IntCC::Equal, code, want);
        self.need(same, other);
        let place = match gives {
            Gives::Own { slot } => self.place(object, usize::from(slot), other)?,
            Gives::Context { up, slot } => {
                let mut context = self.load(I64, call, Layout::FAST_CLOSURE + Layout::CLOSURE_ENV);
                for up in (0..=up).rev() {
                    let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, context, 0);
                    self.need(some, other);
                    if up > 0 {
                        context = self.load(I64, context, Layout::ENV_PARENT);
                    }
                }
                self.slot(context, usize::from(slot))
            }
        };
        let word = self.load(I64, place, 0);
        // The hole, what is made later and accessors are not for others to see.
        self.data(word, other);
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(there, other);
        Some(word)
    }

    /// The caches of the function whose instructions these are.
    fn caches(&mut self) -> Value {
        match self.inner {
            Some(inner) => inner.ics,
            None => self.ics,
        }
    }

    /// The address of cell `place` of those at `offset` from `base`.
    fn cell(&mut self, base: Value, place: Value, offset: usize) -> Option<Value> {
        let place = self.b.ins().ishl_imm_u(place, CELL);
        let at = self.b.ins().iadd(base, place);
        Some(self.b.ins().iadd_imm_s(at, i64::try_from(offset).ok()?))
    }

    /// Where the properties of `holder` are that are not in the object; goes to `other` if there are none, or very many.
    fn store_of(&mut self, holder: Value, other: Block) -> Value {
        let store = self.reference(holder, Layout::OBJECT_STORE, other);
        let head = self.load(I64, store, 0);
        let leaf = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThanOrEqual, head, i64::try_from(Layout::PROPERTY_CELLS).expect("offsets are small"));
        self.need(leaf, other);
        store
    }

    /// The data property that [`Self::property`] is about.
    fn property_word(&mut self, x: usize, other: Block) -> Option<Value> {
        let at = self.property(x, other)?;
        let word = self.load(I64, at, 0);
        if self.raw {
            return Some(word);
        }
        if !self.is_data() {
            self.data(word, other);
        } else if self.source.shapes(self.pc).is_some_and(|shapes| shapes.reach > 0) {
            let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, Reaches::NOTHING.cast_signed());
            self.need(there, other);
        }
        Some(word)
    }

    /// Whether what [`Self::property`] finds is always a value.
    fn is_data(&self) -> bool {
        matches!(self.source.hint(self.pc), Hint::Found { .. }) && self.source.shapes(self.pc).is_some_and(|shapes| shapes.data)
    }

    /// Goes to `other` if the property `word` is an accessor, or made only when somebody asks for it.
    fn data(&mut self, word: Value, other: Block) {
        const { assert!(ValueTag::ACCESSOR == ValueTag::LAZY + 1) };
        let above = self.b.ins().iadd_imm_s(word, (tag(ValueTag::LAZY) << ValueBits::TAG_SHIFT).cast_signed().wrapping_neg());
        let data = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, above, 2 << ValueBits::TAG_SHIFT);
        self.need(data, other);
    }

    /// The export that the instruction found the last time, if the object `word` stands for the same module.
    fn export(&mut self, word: Value, other: Block) -> Option<Value> {
        let at = self.source.cache(self.pc)? as usize * CacheLayout::PROPERTY;
        let caches = self.caches();
        let far = self.load(I64, caches, at + CacheLayout::PROPERTY_FAR);
        let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, far, 0);
        self.need(some, other);
        let [module, generation, place] = [0, 1, 2].map(|i| self.load(I64, far, CacheLayout::FAR_CHAIN + i * 8));
        let same = self.b.ins().icmp(IntCC::Equal, module, word);
        self.need(same, other);
        let now = self.of_context(I64, MachineCtx::GENERATION);
        let same = self.b.ins().icmp(IntCC::Equal, generation, now);
        self.need(same, other);
        let word = self.load(I64, place, 0);
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(there, other);
        Some(word)
    }

    /// Sees to it that register `x` has an object, if it always had and `ask` does not come back: so what follows need not look again.
    fn settle(&mut self, x: usize, ask: Block) {
        let word = self.word(x);
        if !(self.sticks() && self.source.trusts(self.pc) && self.is_plain_after()) || self.seen(x).address.is_some() {
            return;
        }
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, ask);
        }
        self.seen.entry(word).or_default().address = Some(object);
    }

    /// The property that the instruction is for of the object in register `x`; goes to `ask` if it takes the interpreter to get it.
    fn find(&mut self, x: usize, ask: Block) -> Value {
        self.settle(x, ask);
        let before = self.state();
        if self.source.shapes(self.pc).is_some() {
            let found = match self.source.hint(self.pc) {
                Hint::Found { .. } => self.property_word(x, ask),
                Hint::Given { above, slot, gives } => self.given(x, (above, slot, gives), ask),
                _ => None,
            };
            if let Some(word) = found {
                return word;
            }
            self.restore(before.clone());
        }
        if let Some(marked) = self.source.marks(self.pc) {
            return self.find_marked(x, marked, ask);
        }
        self.find_other(x, ask, before)
    }

    /// The property that the instruction is for, which objects of several shapes that came to it have at the same place: the marks of the shape say whether this
    /// one has. That is less to look at than the shapes one after another, or the table of all.
    fn find_marked(&mut self, x: usize, marked: &Marked, ask: Block) -> Value {
        let word = self.word(x);
        let found = self.block();
        let out = self.b.append_block_param(found, I64);
        if let Some(object) = self.marked(x, marked, ask) {
            self.at_marks(object, self.seen(x).marks, marked, ask, |s, at| {
                let word = s.load(I64, at, 0);
                s.b.ins().jump(found, &[BlockArg::Value(word)]);
            });
            self.b.switch_to_block(found);
            return out;
        }
        let other = if marked.whole { self.cold() } else { self.block() };
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        self.at_marks(object, None, marked, other, |s, at| {
            let word = s.load(I64, at, 0);
            s.b.ins().jump(found, &[BlockArg::Value(word)]);
        });
        self.b.switch_to_block(other);
        // What is found out from here on is not so for what was found above.
        let before = self.state();
        let far = self.source.cases(self.pc).iter().any(|case| !matches!(case.what, What::Own { .. }));
        let word = if far {
            self.find_other(x, ask, before.clone())
        } else {
            if (self.inner.is_none() || self.frames) && self.is_plain_after() && !self.seen(x).plain && self.next_use(x).is_some() {
                self.has_tag(word, ValueTag::OBJECT, ask);
            }
            self.find_or(word, ask)
        };
        self.restore(before);
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        out
    }

    /// The object in register `x`, if the instruction always found its property where the marks say and control does not come back from `ask`, where it goes if
    /// this has none. What was read of its shape then need not be read again for what follows: see [`Seen::marks`].
    fn marked(&mut self, x: usize, marked: &Marked, ask: Block) -> Option<Value> {
        if !(marked.whole && self.sticks() && self.source.trusts(self.pc)) {
            return None;
        }
        let word = self.word(x);
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, ask);
        }
        let known = self.seen(x).marks;
        let shape = match known {
            Some((shape, _)) => {
                self.prove(|s| {
                    let handle = s.load(I64, object, Layout::OBJECT_SHAPE);
                    let own = s.load(I64, handle, 0);
                    s.b.ins().icmp(IntCC::Equal, own, shape)
                });
                shape
            }
            None => self.shape_of(object, ask),
        };
        // Wherever the property is, there are all before it.
        let least = marked.at.iter().min().map_or(0, |&slot| slot + 1);
        let len = known.map_or(ShapeMarks::ALWAYS, |(_, len)| len);
        if len < least {
            self.is_longer(shape, least - 1, ask);
        }
        let seen = self.seen.entry(word).or_default();
        (seen.address, seen.marks) = (Some(object), Some((shape, len.max(least))));
        Some(object)
    }

    /// Where the shape of `object` is; goes to `other` if it has none.
    fn shape_of(&mut self, object: Value, other: Block) -> Value {
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        self.need(shape, other);
        self.load(I64, shape, 0)
    }

    /// Goes to `other` if the shape at `shape` has no property at `slot`.
    fn is_longer(&mut self, shape: Value, slot: usize, other: Block) {
        let len = self.load(I32, shape, Layout::HANDLE_TO_DATA + ShapeMarks::LEN);
        let there = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, len, i64::try_from(slot).unwrap_or(i64::MAX));
        self.need(there, other);
    }

    /// Has `go` go on with the address of the property of `object` where its marks say that this is; control goes to `other` if they do not, and is nowhere then.
    /// `known`: see [`Seen::marks`].
    fn at_marks(&mut self, object: Value, known: Option<(Value, usize)>, marked: &Marked, other: Block, mut go: impl FnMut(&mut Self, Value)) {
        let (shape, len) = known.unwrap_or_else(|| (self.shape_of(object, other), ShapeMarks::ALWAYS));
        for (i, &slot) in marked.at.iter().enumerate() {
            let next = if i + 1 == marked.at.len() { other } else { self.block() };
            if slot >= len {
                self.is_longer(shape, slot, next);
            }
            let mark = self.load(I16, shape, Layout::HANDLE_TO_DATA + ShapeMarks::FIRST + slot * ShapeMarks::SIZE);
            let is = self.b.ins().icmp_imm_u(IntCC::Equal, mark, i64::from(marked.mark));
            self.need(is, next);
            match self.place_in(object, slot, true, other) {
                Some(at) => go(self, at),
                None => _ = self.b.ins().jump(other, &[]),
            }
            if next != other {
                self.b.switch_to_block(next);
            }
        }
    }

    /// As [`Self::find`], for an instruction that may find any object. `before` is what was known before.
    fn find_other(&mut self, x: usize, ask: Block, before: State) -> Value {
        if !self.source.cases(self.pc).is_empty() {
            return self.find_among(x, ask);
        }
        let word = self.word(x);
        // Then the table is right more often than what came last. What all arrays have is in an object with more properties than one block has.
        if self.source.is_varied(self.pc) && !matches!(self.source.hint(self.pc), Hint::Export | Hint::Text { .. }) || matches!(self.source.hint(self.pc), Hint::Found { above: 1.., bare: true, .. }) {
            if (self.inner.is_none() || self.frames) && self.is_plain_after() && !self.seen(x).plain && self.next_use(x).is_some() {
                self.has_tag(word, ValueTag::OBJECT, ask);
            }
            return self.find_or(word, ask);
        }
        let (other, found) = (self.cold(), self.block());
        let out = self.b.append_block_param(found, I64);
        let common = match self.source.hint(self.pc) {
            Hint::Export => self.export(word, other),
            Hint::Given { above, slot, gives } => self.given(x, (above, slot, gives), other),
            _ => self.property_word(x, other),
        };
        match common {
            Some(word) => self.b.ins().jump(found, &[BlockArg::Value(word)]),
            None => self.b.ins().jump(other, &[]),
        };
        // Objects of many shapes and strings come here.
        self.b.switch_to_block(other);
        self.restore(before);
        if (self.inner.is_none() || self.frames) && self.is_plain_after() && !self.seen(x).plain && self.next_use(x).is_some() {
            // What comes next goes by it.
            self.has_tag(word, ValueTag::OBJECT, ask);
        }
        let word = self.find_or(word, ask);
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        out
    }

    /// The property that the instruction is for of the object `word`, as the executor finds it; goes to `ask` if it takes the interpreter to get it.
    fn find_or(&mut self, word: Value, ask: Block) -> Value {
        let (other, found) = (self.cold(), self.more());
        let out = self.b.append_block_param(found, I64);
        if let Some(word) = self.near(word, other) {
            self.b.ins().jump(found, &[BlockArg::Value(word)]);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(other);
        let word = self.find_far(word, ask);
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        out
    }

    /// The property of the object `word` whose name has the number `name` (either a compile-time constant
    /// or a dynamic runtime `I64` loaded from `prepared.names`), if it is known where that is for objects
    /// of its shape: see [`Shared`]. Goes to `other` if not.
    fn shared(&mut self, word: Value, name: Result<u32, Value>, other: Block) -> Value {
        let object = match self.seen.get(&word).and_then(|seen| seen.address) {
            Some(object) => object,
            None => {
                let object = self.b.ins().bxor_imm_s(word, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
                let is = self.is_address(object);
                self.need(is, other);
                object
            }
        };
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        let bare = if matches!(self.source.hint(self.pc), Hint::Found { bare: true, .. }) { self.more() } else { self.cold() };
        let shaped = self.more();
        let kind = self.b.append_block_param(shaped, I64);
        self.b.ins().brif(shape, shaped, &[BlockArg::Value(shape)], bare, &[]);
        // Without properties the prototype stands for the shape, but does not say what kind of object it is. A dictionary stands for itself.
        self.b.switch_to_block(bare);
        self.class(object, Layout::OBJECT_PLAIN_BIT, other);
        let first = self.load(I64, object, Layout::OBJECT_INLINE);
        let is_dict = self.b.ins().icmp_imm_s(IntCC::Equal, first, Layout::DICT.cast_signed());
        let at = self.b.ins().iconst(I64, Layout::OBJECT_PROTO as i64);
        let of_dict = self.b.ins().iconst(I64, Layout::OBJECT_STORE as i64);
        let at = self.b.ins().select(is_dict, of_dict, at);
        let at = self.b.ins().iadd(object, at);
        let proto = self.load(I64, at, 0);
        let proto = self.pointer(proto);
        self.b.ins().jump(shaped, &[BlockArg::Value(proto)]);
        self.b.switch_to_block(shaped);
        let shape = kind;
        let from = self.b.ins().ishl_imm_u(shape, i64::from(Shared::SHAPE_SHIFT));
        let (from, number) = match name {
            Ok(name) => (
                self.b.ins().iadd_imm_s(from, Shared::from(name) as i64),
                self.b.ins().iconst(I64, (u64::from(name) << Shared::NAME_SHIFT).cast_signed()),
            ),
            Err(name) => {
                // Sanderling: dynamic portable `Shared::from(name)` hash and key shift for shelf code:
                // `(name.wrapping_mul(0x9E37_79B1) >> 7) * Shared::PAIR & Shared::MASK`.
                const {
                    assert!(Shared::PAIR.is_power_of_two());
                    assert!(Shared::MASK < (1 << 25));
                    assert!((((1u64.wrapping_mul(0x9E37_79B1) >> 7) << Shared::PAIR.trailing_zeros()) as usize & Shared::MASK) == Shared::from(1));
                    assert!((((0x1234u64.wrapping_mul(0x9E37_79B1) >> 7) << Shared::PAIR.trailing_zeros()) as usize & Shared::MASK) == Shared::from(0x1234));
                    assert!(((((Shared::NAMES - 1) as u64).wrapping_mul(0x9E37_79B1) >> 7) << Shared::PAIR.trailing_zeros()) as usize & Shared::MASK == Shared::from(Shared::NAMES - 1));
                }
                let hash = self.b.ins().imul_imm_s(name, i64::from(0x9E37_79B1_u32));
                let hash = self.b.ins().ushr_imm_u(hash, 7);
                let hash = self.b.ins().ishl_imm_u(hash, i64::from(Shared::PAIR.trailing_zeros()));
                (self.b.ins().iadd(from, hash), self.b.ins().ishl_imm_u(name, i64::from(Shared::NAME_SHIFT)))
            }
        };
        let from = self.b.ins().band_imm_s(from, Shared::MASK as i64);
        let places = self.places();
        let pair = self.b.ins().iadd(places, from);
        let key = self.b.ins().bor(shape, number);
        let (first, found, second) = (self.more(), self.more(), self.cold());
        let at = self.b.append_block_param(found, I64);
        let is = self.load(I64, pair, Places::SHARED + Shared::KEY);
        let same = self.b.ins().icmp(IntCC::Equal, is, key);
        self.b.ins().brif(same, first, &[], second, &[]);
        self.b.switch_to_block(second);
        let is = self.load(I64, pair, Places::SHARED + Shared::ONE + Shared::KEY);
        let same = self.b.ins().icmp(IntCC::Equal, is, key);
        self.need(same, other);
        let there = self.load(I64, pair, Places::SHARED + Shared::ONE + Shared::AT);
        self.b.ins().jump(found, &[BlockArg::Value(there)]);
        self.b.switch_to_block(first);
        let there = self.load(I64, pair, Places::SHARED + Shared::AT);
        self.b.ins().jump(found, &[BlockArg::Value(there)]);
        self.b.switch_to_block(found);
        let (own, far, inside, store, done) = (self.more(), self.more(), self.more(), self.more(), self.more());
        let out = self.b.append_block_param(done, I64);
        let is_own = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, at, 0);
        self.b.ins().brif(is_own, own, &[], far, &[]);
        self.b.switch_to_block(far);
        let word = self.load(I64, at, 0);
        self.b.ins().jump(done, &[BlockArg::Value(word)]);
        self.b.switch_to_block(own);
        let from = self.b.ins().ireduce(I32, at);
        let from = self.b.ins().uextend(I64, from);
        let in_store = self.b.ins().band_imm_s(at, 1 << Shared::IN_STORE);
        self.b.ins().brif(in_store, store, &[], inside, &[]);
        self.b.switch_to_block(inside);
        let cell = self.b.ins().iadd(object, from);
        let word = self.load(I64, cell, 0);
        self.b.ins().jump(done, &[BlockArg::Value(word)]);
        self.b.switch_to_block(store);
        let cells = self.load(I64, object, Layout::OBJECT_STORE);
        let cells = self.pointer(cells);
        let cell = self.b.ins().iadd(cells, from);
        let word = self.load(I64, cell, 0);
        self.b.ins().jump(done, &[BlockArg::Value(word)]);
        self.b.switch_to_block(done);
        out
    }

    /// Where [`Places`] are.
    fn places(&mut self) -> Value {
        if self.places == 0 { self.of_context(I64, MachineCtx::PLACES) } else { self.b.ins().iconst(I64, self.places as i64) }
    }

    /// The number to compare that of [`Places`] with.
    fn changes(&mut self) -> Value {
        let at = if self.changes == 0 { self.of_context(I64, MachineCtx::CHANGES) } else { self.b.ins().iconst(I64, self.changes as i64) };
        self.load(I64, at, 0)
    }

    /// The property that the instruction is for of the object `word`, if it is known where that is: see [`Places`].
    fn near(&mut self, word: Value, other: Block) -> Option<Value> {
        if let Some(name) = self.source.shared_name(self.pc) {
            let word = self.shared(word, Ok(name), other);
            if !self.raw {
                self.data(word, other);
            }
            return Some(word);
        }
        let w = self.source.code.insns[self.pc];
        let op = w.op();
        let name = if op == Some(Op::CallNamed) { w.d() } else { w.b() };
        if matches!(op, Some(Op::CallNamed | Op::GetNamed)) && Self::is_length(self.source, usize::from(name)) {
            let tag = self.b.ins().iconst(I64, Places::LENGTH_READ.cast_signed());
            let place = self.place_of(word, tag, Layout::OBJECT_ORDINARY_BIT, true, other);
            let word = self.load(I64, place, 0);
            if !self.raw {
                self.data(word, other);
            }
            return Some(word);
        }
        // Sanderling: for portable shelf-cached code (`!trusts`), load `prepared.names[ic_idx]`
        // dynamically via `CallLayout::NAMES` and probe `Places::SHARED` so >1024-key Dicts and
        // polymorphic property reads hit in JIT without baking process-local name IDs or pointers.
        if !self.source.guesses() && matches!(op, Some(Op::CallNamed | Op::GetNamed)) {
            let at = i32::try_from(self.source.cache(self.pc)? as usize * size_of::<u32>()).ok()?;
            let data = self.inner.map_or(self.prepared, |inner| inner.data);
            let names = self.load(I64, data, CallLayout::NAMES);
            let number = self.b.ins().uload32(MemFlagsData::trusted(), names, at);
            // Unsigned `(number - 1) < (Shared::NAMES - 1)` checks `number != 0 && number < Shared::NAMES`.
            let shifted = self.b.ins().iadd_imm_s(number, -1);
            let valid = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, shifted, i64::from(Shared::NAMES - 1));
            self.need(valid, other);
            let word = self.shared(word, Err(number), other);
            if !self.raw {
                self.data(word, other);
            }
            return Some(word);
        }
        let tag = self.tag_here()?;
        let place = self.place_of(word, tag, Layout::OBJECT_PLAIN_BIT, true, other);
        let word = self.load(I64, place, 0);
        if !self.raw {
            self.data(word, other);
        }
        Some(word)
    }

    /// The tag for [`Places`] of the name that the instruction is for. Before that has a number, there is nothing for it there.
    fn tag_here(&mut self) -> Option<Value> {
        let what = match self.source.code.insns.get(self.pc)?.op()? {
            Op::GetNamed | Op::CallNamed => Places::NAME_READ,
            Op::SetNamed | Op::SetNamedSloppy => Places::NAME_WRITTEN,
            Op::DefineNamed => Places::NAME_DEFINED,
            _ => return None,
        };
        if let Some(number) = self.source.number(self.pc) {
            return Some(self.bits(what | u64::from(number)));
        }
        let at = i32::try_from(self.source.cache(self.pc)? as usize * size_of::<u32>()).ok()?;
        let data = self.inner.map_or(self.prepared, |inner| inner.data);
        let names = self.load(I64, data, CallLayout::NAMES);
        let number = self.b.ins().uload32(MemFlagsData::trusted(), names, at);
        Some(self.b.ins().bor_imm_s(number, what.cast_signed()))
    }

    /// What [`Places::tag`] gives for the instruction.
    fn tag_of_place(&mut self) -> Option<Value> {
        let number = u32::try_from(self.pc).ok().filter(|&pc| pc < Places::NUMBERS)?;
        let code = self.inner.map_or(self.prepared, |inner| inner.data);
        Some(self.b.ins().iadd_imm_s(code, (u64::from(number) << Places::NUMBER_SHIFT).cast_signed()))
    }

    /// What [`Places::key_tag`] gives for register `y`; goes to `other` if there is none.
    fn tag_of(&mut self, y: usize, other: Block) -> Value {
        let number = self.known(y).number || self.fact(y) >= Fact::Number;
        let done = self.cold();
        let out = self.b.append_block_param(done, I64);
        // Read before the ways part.
        let (i, whole) = self.index(y);
        if !number {
            let word = self.word(y);
            let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
            let text = self.b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::STRING).cast_signed());
            let rest = self.cold();
            self.b.ins().brif(text, done, &[BlockArg::Value(word)], rest, &[]);
            self.b.switch_to_block(rest);
        }
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        let index = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, i, i64::from(u32::MAX));
        self.need(index, other);
        let tag = self.b.ins().bor_imm_s(i, Places::NUMBER_KEY.cast_signed());
        self.b.ins().jump(done, &[BlockArg::Value(tag)]);
        self.b.switch_to_block(done);
        out
    }

    /// The object `word`, and what the table has for it and `tag`; goes to `other` if it has nothing, or the object's class does not have the bit `class`.
    fn known_place(&mut self, word: Value, tag: Value, class: u8, other: Block) -> (Value, Value) {
        let object = self.b.ins().bxor_imm_s(word, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(object);
        self.need(is, other);
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        // Without properties there is none, and the prototype stands for it.
        let bare = if matches!(self.source.hint(self.pc), Hint::Found { bare: true, .. }) { self.more() } else { self.cold() };
        let shaped = self.more();
        let kind = self.b.append_block_param(shaped, I64);
        self.b.ins().brif(shape, shaped, &[BlockArg::Value(shape)], bare, &[]);
        self.b.switch_to_block(bare);
        self.no_dict(object, other);
        let proto = self.reference(object, Layout::OBJECT_PROTO, other);
        self.b.ins().jump(shaped, &[BlockArg::Value(proto)]);
        self.b.switch_to_block(shaped);
        let place = self.place_for(kind, tag, other);
        self.class(object, class, other);
        (object, place)
    }

    /// The place in the table for `tag` and the shape or whatever else has the number `shape`; goes to `other` if something else is there.
    fn place_for(&mut self, shape: Value, tag: Value, other: Block) -> Value {
        let turned = match self.b.func.dfg.value_def(tag) {
            ValueDef::Result(inst, _) if let InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } = self.b.func.dfg.insts[inst] => {
                self.bits(imm.bits().cast_unsigned().rotate_left(Places::TURN))
            }
            _ => self.b.ins().rotl_imm_u(tag, i64::from(Places::TURN)),
        };
        let mixed = self.b.ins().bxor(shape, turned);
        let mixed = self.b.ins().imul_imm_s(mixed, Places::FACTOR.cast_signed());
        let index = self.b.ins().ushr_imm_u(mixed, i64::from(u64::BITS - Places::SIZE.trailing_zeros()));
        let index = self.b.ins().ishl_imm_u(index, i64::from(Places::PAIR.trailing_zeros()));
        let places = self.places();
        let first = self.b.ins().iadd(places, index);
        let first = self.b.ins().iadd_imm_s(first, Places::PAIRS as i64);
        let (now, then) = (self.changes(), self.load(I64, places, Places::CHANGES));
        let same = self.b.ins().icmp(IntCC::Equal, now, then);
        self.need(same, other);
        let stamp = self.load(I64, places, Places::STAMP);
        let want = self.b.ins().bor(shape, stamp);
        let (cold, found) = (self.cold(), self.block());
        let out = self.b.append_block_param(found, I64);
        let is = self.is_place(first, want, tag);
        self.b.ins().brif(is, found, &[BlockArg::Value(first)], cold, &[]);
        self.b.switch_to_block(cold);
        let second = self.b.ins().iadd_imm_s(first, Places::PLACE as i64);
        let is = self.is_place(second, want, tag);
        self.b.ins().brif(is, found, &[BlockArg::Value(second)], other, &[]);
        self.b.switch_to_block(found);
        out
    }

    /// Whether `place` is for `tag` and `shape`, which has the bits of the last change.
    fn is_place(&mut self, place: Value, shape: Value, tag: Value) -> Value {
        let (is_shape, is_tag) = (self.load(I64, place, Places::SHAPE), self.load(I64, place, Places::TAG));
        let (shape, tag) = (self.b.ins().bxor(is_shape, shape), self.b.ins().bxor(is_tag, tag));
        let differ = self.b.ins().bor(shape, tag);
        self.b.ins().icmp_imm_s(IntCC::Equal, differ, 0)
    }

    /// The address of the object's own property that [`Places::CELL`] was `at` for.
    fn own_place(&mut self, object: Value, at: Value) -> Value {
        let store = self.load(I64, object, Layout::OBJECT_STORE);
        let store = self.b.ins().ishl_imm_u(store, 16);
        let store = self.b.ins().ushr_imm_u(store, 16);
        let in_store = self.b.ins().band_imm_s(at, 1 << Places::IN_STORE);
        let base = self.b.ins().select(in_store, store, object);
        let from = self.from_start(at);
        self.b.ins().iadd(base, from)
    }

    /// How many bytes from the start of the object or its store that is.
    fn from_start(&mut self, at: Value) -> Value {
        let from = self.b.ins().ushr_imm_u(at, i64::from(Places::AT));
        self.b.ins().band_imm_s(from, (1 << Places::AT_BITS) - 1)
    }

    /// The address of the cell with the property of the object `word` that is known by `tag`, which is the object's own unless `above`; goes to `other` if
    /// there is none in the table, or the
    /// object's class does not have the bit `class`.
    fn place_of(&mut self, word: Value, tag: Value, class: u8, above: bool, other: Block) -> Value {
        let (object, place) = self.known_place(word, tag, class, other);
        let (far, own, read) = (self.more(), self.more(), self.more());
        let at = self.b.append_block_param(read, I64);
        let cell = self.load(I64, place, Places::CELL);
        let is_own = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, cell, 0);
        self.b.ins().brif(is_own, own, &[], if above { far } else { other }, &[]);
        if above {
            self.b.switch_to_block(far);
            let proto = self.load(I64, object, Layout::OBJECT_PROTO);
            let proto = self.pointer(proto);
            let want = self.load(I64, place, Places::WITH);
            let same = self.b.ins().icmp(IntCC::Equal, proto, want);
            self.b.ins().brif(same, read, &[BlockArg::Value(cell)], other, &[]);
        }
        self.b.switch_to_block(own);
        let cell = self.own_place(object, cell);
        self.b.ins().jump(read, &[BlockArg::Value(cell)]);
        self.b.switch_to_block(read);
        at
    }

    /// Writes `v` to the property of the object in register `x` that the instruction at hand is for, also if the object gets it by that, and goes to
    /// `done`; goes to `other` if it is not known where that is. A property that is there already is only written to if `assign`. The object's class has
    /// to have the bit `class`, and to be plain if it gets the property.
    fn set_known(&mut self, x: usize, tag: Value, class: u8, assign: bool, v: Value, done: Block, other: Block) {
        let word = self.word(x);
        let (object, place) = self.known_place(word, tag, class, other);
        let (adds, there) = (self.cold(), self.cold());
        let (at, to) = (self.load(I64, place, Places::CELL), self.load(I64, place, Places::WITH));
        let own = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, at, 0);
        self.need(own, other);
        self.b.ins().brif(to, adds, &[], if assign { there } else { other }, &[]);
        let pointer = |s: &mut Self, at| {
            let word = s.load(I64, object, at);
            let word = s.b.ins().ishl_imm_u(word, 16);
            s.b.ins().ushr_imm_u(word, 16)
        };
        self.b.switch_to_block(there);
        if assign {
            let cell = self.own_place(object, at);
            self.write(v, cell, other);
            self.b.ins().jump(done, &[]);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(adds);
        if class != Layout::OBJECT_PLAIN_BIT {
            self.class(object, Layout::OBJECT_PLAIN_BIT, other);
        }
        self.is_open(object, other);
        let want = self.b.ins().ishl_imm_u(at, 16);
        let want = self.b.ins().ushr_imm_u(want, 16);
        let proto = pointer(self, Layout::OBJECT_PROTO);
        let same = self.b.ins().icmp(IntCC::Equal, proto, want);
        self.need(same, other);
        let in_store = self.b.ins().band_imm_s(at, 1 << Places::IN_STORE);
        let from = self.from_start(at);
        let (stored, write) = (self.cold(), self.cold());
        let base = self.b.append_block_param(write, I64);
        self.b.ins().brif(in_store, stored, &[], write, &[BlockArg::Value(object)]);
        self.b.switch_to_block(stored);
        let cell = self.b.ins().iadd_imm_s(from, -(Layout::STORE_CELLS as i64));
        let cell = self.b.ins().ushr_imm_u(cell, i64::from(Layout::CELL.trailing_zeros()));
        let store = self.store_with_room(object, cell, other);
        self.b.ins().jump(write, &[BlockArg::Value(store)]);
        self.b.switch_to_block(write);
        let cell = self.b.ins().iadd(base, from);
        self.store(v, cell, 0);
        self.store(to, object, Layout::OBJECT_SHAPE);
        self.b.ins().jump(done, &[]);
    }

    /// As [`Self::find_or`], by way of the executor.
    fn find_far(&mut self, word: Value, ask: Block) -> Value {
        if self.inner.is_some() && !self.frames {
            self.b.ins().jump(ask, &[]);
            let never = self.cold();
            self.b.switch_to_block(never);
            return self.bits(ValueBits::UNDEFINED);
        }
        if let Ok(pc) = u16::try_from(self.pc) {
            let helper = self.helper(Helpers::FIND_IN);
            let data = self.inner.map_or(self.prepared, |inner| inner.data);
            let at = self.b.ins().iadd_imm_s(data, (u64::from(pc) << Helpers::PC_SHIFT).cast_signed());
            let word = self.native(self.answer, helper, at, Some(word));
            let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
            self.need(there, ask);
            return word;
        }
        let helper = self.helper(Helpers::FIND);
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
        self.open();
        let word = self.native(self.find, helper, pc, Some(word));
        self.close();
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(there, ask);
        word
    }

    /// Goes to `made` with a function's `context` as a value, which is undefined if it has none.
    fn context_or_none(&mut self, context: Value, made: Block) {
        let none = self.cold();
        self.need(context, none);
        let word = self.b.ins().bxor_imm_s(context, (tag(ValueTag::CONTEXT) << ValueBits::TAG_SHIFT).cast_signed());
        self.b.ins().jump(made, &[BlockArg::Value(word)]);
        self.b.switch_to_block(none);
        let undefined = self.bits(ValueBits::UNDEFINED);
        self.b.ins().jump(made, &[BlockArg::Value(undefined)]);
    }

    /// The next instruction that may read register `r`, if it surely comes after the one at hand and nothing goes there from elsewhere.
    fn next_use(&self, r: usize) -> Option<Op> {
        /// How many instructions to look at.
        const FAR: usize = 12;
        let r = r.checked_sub(self.first())?;
        for (pc, &w) in self.source.code.insns.iter().enumerate().skip(self.pc + 1).take(FAR) {
            if self.at.contains_key(&pc) {
                return None;
            }
            let op = w.op()?;
            let writes = Writes::of(op, w);
            let [d, x, y] = [w.d(), w.a(), w.b()].map(usize::from);
            // Some of these are not registers. That may only be taken for a use that there is not.
            if x == r || y == r || op == Op::CallNamed && y + 1 == r || op == Op::ForInNext && [y + 1, y + 3].contains(&r) || d == r && !matches!(writes, Writes::One(_)) {
                return Some(op);
            }
            if writes.to(r) {
                return None;
            }
        }
        None
    }

    /// Ends the common case, that `made` goes to its register, has the interpreter do the others from `ask`, and goes on after both. What
    /// was in registers of the machine stays there if it is needed soon.
    ///
    /// `made` is the register, the word and its tag, if that is always the same. After the common case, register `sure.0` holds something with the
    /// tag `sure.1`, and that is so after the others too: else the interpreter goes on there.
    fn word_or_ask(&mut self, op: Op, made: Option<(usize, Value, Option<u8>)>, sure: Option<(usize, u8)>, ask: Block) {
        let d = made.map(|(d, ..)| d);
        let sure = sure.filter(|&(r, t)| self.next_use(r).is_some() && (t == ValueTag::CONTEXT) == (d == Some(r)));
        if let Some((d, word, t)) = made {
            self.store(word, self.window, d * 8);
            self.known.insert(d, Known { word: Some(word), tag: t.map(tag), ..Known::default() });
        }
        let done = self.block();
        let sticks = self.sticks();
        let out = made.filter(|_| !sticks).map(|(_, word, _)| (word, self.b.append_block_param(done, I64)));
        let given: Vec<BlockArg> = out.iter().map(|&(word, _)| BlockArg::Value(word)).collect();
        self.b.ins().jump(done, &given);
        self.b.switch_to_block(ask);
        if self.back_after(op) {
            if let Some((r, t)) = sure {
                let word = self.load(I64, self.window, r * 8);
                let after = self.after();
                self.has_tag(word, t, after);
            }
            let given: Vec<BlockArg> = d.iter().map(|&d| BlockArg::Value(self.load(I64, self.window, d * 8))).collect();
            self.b.ins().jump(done, &given);
        }
        self.b.switch_to_block(done);
        if let (Some(d), Some((_, out))) = (d, out) {
            // It may be what the interpreter found: nothing that is known of `word` is so of that.
            self.known.entry(d).or_default().word = Some(out);
        }
        if let Some((r, t)) = sure {
            let known = self.known.entry(r).or_default();
            known.tag = Some(tag(t));
            if let Some(word) = known.word.filter(|_| t == ValueTag::OBJECT) {
                self.seen.entry(word).or_default().plain = true;
            }
        }
    }

    /// Goes on if `word` has the tag `t` and is, for [`ValueTag::OBJECT`], an object as [`Known::plain`] says, else to `other`.
    fn has_tag(&mut self, word: Value, t: u8, other: Block) {
        let address = self.b.ins().bxor_imm_s(word, (tag(t) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(address);
        self.need(is, other);
        if t == ValueTag::OBJECT {
            self.class(address, Layout::OBJECT_PLAIN_BIT, other);
        }
    }

    /// Writes the `length` of `word`, from register `x`, to `d` and goes to `after` with it, if that is a typed array. Else control goes on.
    fn typed_length(&mut self, d: usize, x: usize, word: Value, after: Block) {
        let kept = self.views.get(&(self.copies.of(x), LENGTH)).copied();
        // In a loop it is looked for once.
        let (found, look, other) = (self.block(), if kept.is_some() { self.cold() } else { self.block() }, self.cold());
        let at = self.b.append_block_param(found, I64);
        if let Some(kept) = kept {
            let [last, view] = kept.map(|var| self.b.use_var(var));
            let same = self.b.ins().icmp(IntCC::Equal, last, word);
            self.b.ins().brif(same, found, &[BlockArg::Value(view)], look, &[]);
        } else {
            self.b.ins().jump(look, &[]);
        }
        self.b.switch_to_block(look);
        let asks = self.inner.is_none() || self.frames;
        let ask = if asks { self.cold() } else { other };
        if let Some(view) = self.view_with_length(word, ask) {
            self.b.ins().jump(found, &[BlockArg::Value(view)]);
        }
        if asks {
            self.b.switch_to_block(ask);
            self.ask_length(word, found, other);
        }
        self.b.switch_to_block(found);
        self.prove_view(at, word);
        if let Some([last, view]) = kept {
            self.b.def_var(last, word);
            self.b.def_var(view, at);
        }
        let length = self.load(I64, at, Views::LENGTH);
        let float = self.b.ins().fcvt_from_sint(F64, length);
        self.store(float, self.window, d * 8);
        self.b.ins().jump(after, &[BlockArg::Value(float)]);
        self.b.switch_to_block(other);
    }

    /// The place among [`Views`] that is for `word`, or goes to `other` unless that is a typed array whose `length` is known to be the one of all of them.
    fn view_with_length(&mut self, word: Value, other: Block) -> Option<Value> {
        let object = self.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(object);
        self.need(is, other);
        let view = self.view_of(object)?;
        self.view_is(view, object, other);
        let changes = self.changes();
        let [proto, shape] = [Layout::OBJECT_PROTO, Layout::OBJECT_SHAPE].map(|at| self.load(I64, object, at));
        let proto = self.pointer(proto);
        let [had, then] = [Views::PROTO, Views::CHANGES].map(|at| self.load(I64, view, at));
        let (proto, changes) = (self.b.ins().bxor(proto, had), self.b.ins().bxor(changes, then));
        let either = [changes, shape].into_iter().fold(proto, |all, one| self.b.ins().bor(all, one));
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, either, 0);
        self.need(same, other);
        self.no_dict(object, other);
        Some(view)
    }

    /// Goes to `found` with the place that the engine finds among [`Views`] for `word`, or to `other` if that is no typed array.
    fn ask_length(&mut self, word: Value, found: Block, other: Block) {
        let helper = self.helper(Helpers::LENGTH);
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
        self.open();
        let view = self.native(self.find, helper, pc, Some(word));
        self.close();
        // It may have the place of another one that was found before.
        self.forget_views();
        self.b.ins().brif(view, found, &[BlockArg::Value(view)], other, &[]);
    }

    /// The `length` of an array or a string.
    fn length(&mut self, d: usize, x: usize) {
        let word = self.word(x);
        let find = if matches!(self.source.hint(self.pc), Hint::Length | Hint::Found { .. }) { self.block() } else { self.cold() };
        let (array, other, text, ask, done) = (self.block(), self.block(), self.block(), self.cold(), self.block());
        let length = self.b.append_block_param(done, I32);
        let is = self.is_tag(word, ValueTag::OBJECT);
        self.b.ins().brif(is, array, &[], other, &[]);
        self.b.switch_to_block(array);
        let object = self.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        self.class(object, Layout::OBJECT_ARRAY_BIT, find);
        let (elements, sparse) = (self.load(I32, object, Layout::ARRAY_LEN), self.load(I32, object, Layout::ARRAY_SPARSE_LEN));
        let longer = self.b.ins().umax(elements, sparse);
        self.b.ins().jump(done, &[BlockArg::Value(longer)]);
        self.b.switch_to_block(other);
        let is = self.is_tag(word, ValueTag::STRING);
        self.b.ins().brif(is, text, &[], ask, &[]);
        self.b.switch_to_block(text);
        let string = self.b.ins().bxor_imm_s(word, (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed());
        let units = self.load(I32, string, Layout::STR_UNITS);
        self.b.ins().jump(done, &[BlockArg::Value(units)]);
        self.b.switch_to_block(done);
        let float = self.b.ins().fcvt_from_uint(F64, length);
        let after = self.block();
        let out = self.b.append_block_param(after, F64);
        self.store(float, self.window, d * 8);
        self.b.ins().jump(after, &[BlockArg::Value(float)]);
        // Of a typed array, for one, the getter says it.
        self.b.switch_to_block(find);
        if self.finds_plain() {
            // It is a property as any other. What is learned of the object on this way is not so on the others, which all meet after it.
            let other = self.cold();
            let before = self.state();
            if let Some(found) = self.property_word(x, other) {
                self.store(found, self.window, d * 8);
                let float = self.b.ins().bitcast(F64, MemFlagsData::new(), found);
                self.b.ins().jump(after, &[BlockArg::Value(float)]);
            } else {
                self.b.ins().jump(other, &[]);
            }
            self.b.switch_to_block(other);
            self.restore(before);
        }
        self.typed_length(d, x, word, after);
        let found = self.find_or(word, ask);
        self.store(found, self.window, d * 8);
        let float = self.b.ins().bitcast(F64, MemFlagsData::new(), found);
        self.b.ins().jump(after, &[BlockArg::Value(float)]);
        self.b.switch_to_block(ask);
        if self.back_after(Op::GetNamed) {
            let float = self.load(F64, self.window, d * 8);
            self.b.ins().jump(after, &[BlockArg::Value(float)]);
        }
        self.b.switch_to_block(after);
        self.known.insert(d, Known { float: Some(out), ..Known::default() });
    }

    /// The address of the element of the array in register `x` that register `y` says, or goes to `other`.
    fn element(&mut self, x: usize, y: usize, to: Use, other: Block) -> Option<Value> {
        self.element_in(x, y, to, other).map(|(place, _)| place)
    }

    /// Sanderling: as [`Self::element`] for [`Use::Write`], routing `i == arr.len` directly to `append`
    /// and other array misses directly to `slowly` (skipping string/object `tag_of` + `set_known`).
    fn element_write(&mut self, x: usize, y: usize, other: Block, append: Block, slowly: Block) -> Option<Value> {
        let (i, whole) = self.index(y);
        self.word(x);
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        self.element_at_split(x, i, false, Use::Write, other, Some((append, slowly))).map(|(place, _)| place)
    }

    /// As [`Self::element`], with what [`Self::element_at`] says of the others.
    fn element_in(&mut self, x: usize, y: usize, to: Use, other: Block) -> Option<(Value, (Value, Value))> {
        // Read before the common case parts from the others, so that it is there after both.
        let (i, whole) = self.index(y);
        self.word(x);
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        self.element_at(x, i, false, to, other)
    }

    /// Whether the instruction is taken to meet only elements of arrays: numbers say which, and it is one of a few for the array in register `x`.
    fn takes_list(&self, x: usize, y: usize) -> bool {
        self.sticks() && (self.known(y).number || self.fact(y) >= Fact::Number) && (self.seen(x).list.is_some() || self.is_used_again(x))
    }

    /// Whether other elements of the array in register `x` are read or written before long, by instructions that nothing comes between.
    fn is_used_again(&self, x: usize) -> bool {
        /// How many instructions to look at.
        const FAR: usize = 24;
        let Some(r) = x.checked_sub(self.first()) else { return false };
        for (pc, &w) in self.source.code.insns.iter().enumerate().skip(self.pc + 1).take(FAR) {
            let Some(op) = w.op().filter(|_| !self.at.contains_key(&pc)) else { return false };
            if matches!(op, Op::GetKeyed | Op::SetKeyed | Op::SetKeyedSloppy) && usize::from(w.a()) == r {
                return true;
            }
            if Shape::calls(op) || Writes::of(op, w).to(r) {
                return false;
            }
        }
        false
    }

    /// As [`Self::element`] for an instruction that is only ever to meet such elements. The next one that meets the same array looks at less.
    fn element_again(&mut self, x: usize, y: usize, to: Use, other: Block) -> Option<Value> {
        let (i, whole) = self.index(y);
        let word = self.word(x);
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        let seen = self.seen(x);
        let Some((first, count)) = seen.list else {
            let sticks = self.sticks();
            let (place, list) = self.element_at(x, i, sticks, to, other)?;
            if sticks {
                let seen = self.seen.entry(word).or_default();
                (seen.list, seen.open) = (Some(list), seen.open || to == Use::Write);
            }
            return Some(place);
        };
        if to == Use::Write && !seen.open {
            let (object, is) = self.address(x, ValueTag::OBJECT);
            if let Some(is) = is {
                self.need(is, other);
            }
            self.list(object, to, other);
            if self.sticks() {
                self.seen.entry(word).or_default().open = true;
            }
        }
        let (near, far, found) = (self.block(), self.cold(), self.block());
        let place = self.b.append_block_param(found, I64);
        let within = self.b.ins().icmp(IntCC::UnsignedLessThan, i, count);
        self.b.ins().brif(within, near, &[], far, &[]);
        self.b.switch_to_block(near);
        let at = self.b.ins().ishl_imm_u(i, CELL);
        let at = self.b.ins().iadd(first, at);
        self.b.ins().jump(found, &[BlockArg::Value(at)]);
        self.b.switch_to_block(far);
        let (at, _) = self.element_at(x, i, false, to, other)?;
        self.b.ins().jump(found, &[BlockArg::Value(at)]);
        self.b.switch_to_block(found);
        Some(place)
    }

    /// The address of element `i` of the array in register `x`, and that of its first one with how many there are after that, which is none if they are in pieces. The
    /// last is only for a `list`.
    fn element_at(&mut self, x: usize, i: Value, list: bool, to: Use, other: Block) -> Option<(Value, (Value, Value))> {
        self.element_at_split(x, i, list, to, other, None)
    }

    /// As [`Self::element_at`], optionally splitting write misses on writable arrays into `append` (`i == len`) and `slowly` (other array misses).
    fn element_at_split(&mut self, x: usize, i: Value, list: bool, to: Use, other: Block, split: Option<(Block, Block)>) -> Option<(Value, (Value, Value))> {
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        self.list(object, to, other);
        // Once `self.list` succeeds, `object` is an array (lacks `OBJECT_ORDINARY_BIT`), so any
        // further write miss skips `set_known` and goes straight to `slowly`.
        let miss = split.map_or(other, |(_, slowly)| slowly);
        let (index, reach) = (i, self.cold());
        let check_append = split.map(|_| self.cold());
        let beyond = if to == Use::Read {
            reach
        } else if let Some(check) = check_append {
            check
        } else {
            other
        };
        let length = self.load(I32, object, Layout::ARRAY_LEN);
        // No array has as many elements as a number below zero is without its sign.
        let i = match self.b.func.dfg.value_def(i) {
            ValueDef::Result(inst, _)
                if let InstructionData::Unary { opcode: Opcode::Sextend, arg } = self.b.func.dfg.insts[inst]
                    && self.b.func.dfg.value_type(arg) == I32 =>
            {
                let within = self.b.ins().icmp(IntCC::UnsignedLessThan, arg, length);
                self.need(within, beyond);
                self.b.ins().uextend(I64, arg)
            }
            _ => {
                let length = self.b.ins().uextend(I64, length);
                let within = self.b.ins().icmp(IntCC::UnsignedLessThan, i, length);
                self.need(within, beyond);
                i
            }
        };
        let root = self.reference(object, Layout::ARRAY_ROOT, miss);
        let head = self.load(I64, root, 0);
        let (node, found) = (self.block(), self.block());
        let [piece, at, count] = [(); 3].map(|()| self.b.append_block_param(found, I64));
        let whole = i64::try_from(Layout::LEAF_CELLS).ok()?;
        // That of a store with others below it is below zero.
        let within = self.b.ins().icmp(IntCC::SignedLessThan, i, head);
        let both = if list {
            let length = self.b.ins().uextend(I64, length);
            self.b.ins().umin(head, length)
        } else {
            head
        };
        self.b.ins().brif(within, found, &[root, i, both].map(BlockArg::Value), node, &[]);
        self.b.switch_to_block(node);
        let (two, last) = (self.cold(), self.block());
        let [above, place] = [(); 2].map(|()| self.b.append_block_param(last, I64));
        let one = self.b.ins().icmp_imm_s(IntCC::Equal, head, (Layout::STORE_NODE + 1).cast_signed() as i64);
        self.b.ins().brif(one, last, &[root, i].map(BlockArg::Value), two, &[]);
        self.b.switch_to_block(two);
        // One that is deeper still has more than two million elements.
        let deep = self.b.ins().icmp_imm_s(IntCC::Equal, head, (Layout::STORE_NODE + 2).cast_signed() as i64);
        self.need(deep, reach);
        let bits = i64::from(Layout::LEAF_CELLS.trailing_zeros());
        let which = self.b.ins().ushr_imm_u(i, 2 * bits);
        let which = self.b.ins().ishl_imm_u(which, 3);
        let kid = self.b.ins().iadd(root, which);
        let kid = self.reference(kid, Layout::STORE_CELLS, miss);
        let rest = self.b.ins().band_imm_s(i, whole * whole - 1);
        self.b.ins().jump(last, &[kid, rest].map(BlockArg::Value));
        self.b.switch_to_block(last);
        let which = self.b.ins().ushr_imm_u(place, bits);
        let which = self.b.ins().ishl_imm_u(which, 3);
        let kid = self.b.ins().iadd(above, which);
        let kid = self.reference(kid, Layout::STORE_CELLS, miss);
        let rest = self.b.ins().band_imm_s(place, whole - 1);
        let none = self.b.ins().iconst(I64, 0);
        self.b.ins().jump(found, &[kid, rest, none].map(BlockArg::Value));
        self.b.switch_to_block(reach);
        let to = self.of_context(I64, MachineCtx::REACH);
        let nothing = self.b.ins().iconst(I32, 0);
        let call = self.b.ins().call_indirect(self.next, to, &[object, nothing, index, index]);
        self.reads(call);
        let place = self.b.inst_results(call)[0];
        self.need(place, miss);
        let none = self.b.ins().iconst(I64, 0);
        self.b.ins().jump(found, &[place, none, none].map(BlockArg::Value));
        if let (Some(check), Some((append, slowly))) = (check_append, split) {
            self.b.switch_to_block(check);
            let len = self.b.ins().uextend(I64, length);
            let at_end = self.b.ins().icmp(IntCC::Equal, index, len);
            self.b.ins().brif(at_end, append, &[], slowly, &[]);
        }
        self.b.switch_to_block(found);
        let at = self.b.ins().ishl_imm_u(at, CELL);
        Some((self.b.ins().iadd(piece, at), (piece, count)))
    }

    /// Whether the instruction is in a loop that calls something and counts register `y` up by one each time.
    fn goes_over(&self, y: usize) -> bool {
        /// How many instructions to look at.
        const FAR: usize = 400;
        let Some(r) = y.checked_sub(self.first()) else { return false };
        let (mut calls, mut counts) = (false, false);
        for (pc, &w) in self.source.code.insns.iter().enumerate().skip(self.pc + 1).take(FAR) {
            let Some(op) = w.op() else { return false };
            calls |= Shape::calls(op);
            if (op == Op::LoopInc || op == Op::AddImm && w.d() == w.a() && w.b() == 1) && usize::from(w.a()) == r {
                counts = true;
            } else if Writes::of(op, w).to(r) {
                return false;
            }
            if Shape::target(pc, w, op).is_some_and(|to| to <= self.pc) {
                return calls && counts;
            }
        }
        false
    }

    /// If such a loop has come to the element at `place`: has the memory of the next objects on its way. The last is what [`Self::element_at`] says of the
    /// others.
    fn ahead_of(&mut self, y: usize, place: Value, (first, count): (Value, Value)) {
        if !self.goes_over(y) {
            return;
        }
        let end = self.b.ins().ishl_imm_u(count, CELL);
        let end = self.b.ins().iadd(first, end);
        let left = self.b.ins().isub(end, place);
        let left = self.b.ins().sshr_imm_u(left, CELL);
        let (some, on) = (self.block(), self.block());
        let more = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, left, 1);
        self.b.ins().brif(more, some, &[], on, &[]);
        self.b.switch_to_block(some);
        let left = self.b.ins().ireduce(I32, left);
        let first = self.b.ins().iadd_imm_s(place, i64::try_from(Layout::STORE_CELLS).unwrap_or(0));
        let helper = self.helper(Helpers::AHEAD_OF);
        self.native(self.find, helper, left, Some(first));
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(on);
    }

    /// The next element, into `d`, of the array that the iterator record at `x` goes through, and false into `done`.
    fn iterate(&mut self, d: usize, x: usize, done: usize) -> Option<()> {
        let (other, ask, next) = (self.block(), self.cold(), self.block());
        let index = x + 3;
        // Whether it is over. The branch by that comes next mostly, and is left out then: see [`crate::tidy::shorten`].
        let sticks = self.sticks();
        let truth = sticks.then(|| self.b.append_block_param(next, I8));
        let [yes, no] = [1, 0].map(|is| if sticks { vec![BlockArg::Value(self.b.ins().iconst(I8, is))] } else { Vec::new() });
        let float = self.float(index);
        self.word(x);
        let place = self.element(x, index, Use::ReadWhole, other)?;
        let word = self.load(I64, place, Layout::STORE_CELLS);
        let one = self.b.ins().f64const(1.0);
        let after = self.b.ins().fadd(float, one);
        let more = self.b.ins().iconst(I64, ValueBits::FALSE.cast_signed());
        self.store(word, self.window, d * 8);
        self.store(more, self.window, done * 8);
        self.store(after, self.window, index * 8);
        self.b.ins().jump(next, &no);
        self.b.switch_to_block(other);
        // At its end there is no more to it than that.
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, ask);
        }
        let step = self.block();
        self.class(object, Layout::OBJECT_ARRAY_BIT, step);
        let (elements, sparse) = (self.load(I32, object, Layout::ARRAY_LEN), self.load(I32, object, Layout::ARRAY_SPARSE_LEN));
        let length = self.b.ins().umax(elements, sparse);
        let length = self.b.ins().fcvt_from_uint(F64, length);
        let over = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, float, length);
        self.need(over, ask);
        let none = self.bits(ValueBits::UNDEFINED);
        let over = self.bits(ValueBits::TRUE);
        self.store(none, self.window, d * 8);
        self.store(over, self.window, done * 8);
        self.b.ins().jump(next, &yes);
        self.b.switch_to_block(step);
        if let Some(places) = Helpers::next_places(d, done) {
            let helper = self.helper(Helpers::NEXT);
            let (places, of) = (self.b.ins().iconst(I32, i64::from(places)), self.b.ins().iconst(I64, i64::try_from(x).ok()?));
            let call = self.b.ins().call_indirect(self.next, helper, &[self.ctx, places, self.window, of]);
            let made = self.b.inst_results(call)[0];
            let stepped = self.block();
            self.b.ins().brif(made, stepped, &[], ask, &[]);
            self.b.switch_to_block(stepped);
            let is = sticks.then(|| {
                let word = self.load(I64, self.window, done * 8);
                BlockArg::Value(self.b.ins().icmp_imm_s(IntCC::Equal, word, ValueBits::TRUE.cast_signed()))
            });
            self.b.ins().jump(next, is.as_slice());
        } else {
            self.b.ins().jump(ask, &[]);
        }
        self.b.switch_to_block(ask);
        if self.back_after(Op::IteratorNext) {
            self.b.ins().jump(next, &[]);
        }
        self.b.switch_to_block(next);
        for r in [d, done, index] {
            self.known.remove(&r);
        }
        if truth.is_some() {
            self.known.insert(done, Known { truth, tag: Some(tag(ValueTag::BOOL)), ..Known::default() });
        }
        Some(())
    }

    /// The array in register `x`, if a loop over it is one over its elements: see [`Walk`]. Goes to `other` if not.
    fn walked(&mut self, x: usize, other: Block) -> Value {
        let word = self.word(x);
        let object = self.bare(x, other);
        let proto = self.reference(object, Layout::OBJECT_PROTO, other);
        self.walks(proto, other);
        let helper = self.helper(Helpers::AHEAD);
        let none = self.b.ins().iconst(I32, 0);
        self.native(self.find, helper, none, Some(object));
        word
    }

    /// Where the array in register `x` is, if that has no symbols, or goes to `other`.
    fn bare(&mut self, x: usize, other: Block) -> Value {
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        let class = self.load(I8, object, Layout::OBJECT_CLASS);
        let class = self.b.ins().band_imm_s(class, i64::from(Layout::OBJECT_ARRAY_BIT | Layout::OBJECT_SYMBOLS_BIT));
        let bare = self.b.ins().icmp_imm_s(IntCC::Equal, class, i64::from(Layout::OBJECT_ARRAY_BIT));
        self.need(bare, other);
        object
    }

    /// `Runtime::TakeElements` for the array in register `y`, whose first elements go to the `count` registers after it.
    fn take_elements(&mut self, y: usize, count: usize, other: Block) {
        let object = self.bare(y, other);
        let proto = self.reference(object, Layout::OBJECT_PROTO, other);
        self.walks(proto, other);
        self.quiet(other);
        let least = i64::try_from(count).unwrap_or(i64::MAX);
        let length = self.load(I32, object, Layout::ARRAY_LEN);
        let enough = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, length, least);
        self.need(enough, other);
        let root = self.reference(object, Layout::ARRAY_ROOT, other);
        // Below zero in a store with others below it.
        let head = self.load(I64, root, 0);
        let enough = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, head, least);
        self.need(enough, other);
        for i in 0..count {
            let word = self.load(I64, root, Layout::STORE_CELLS + i * 8);
            self.store(word, self.window, (y + 1 + i) * 8);
        }
        let yes = self.bits(ValueBits::TRUE);
        self.store(yes, self.window, y * 8);
        self.known.retain(|&r, _| r < y || r > y + count);
    }

    /// Goes to `other` if a loop over an array that is left early could have a `return` to call. Only after [`Self::walks`].
    fn quiet(&mut self, other: Block) {
        let walk = self.of_context(I64, MachineCtx::WALK);
        let [changes, quiet] = [Walk::CHANGES, Walk::QUIET].map(|at| self.load(I64, walk, at));
        let same = self.b.ins().icmp(IntCC::Equal, changes, quiet);
        self.need(same, other);
    }

    /// The prototype of the arrays that the running function makes, if a loop over one needs no iterator, or goes to `other`.
    fn walks_own(&mut self, other: Block) -> Value {
        let place = self.of_context(I64, MachineCtx::LIST);
        let proto = self.load(I64, place, 0);
        self.walks(proto, other);
        self.b.ins().bor_imm_s(proto, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed())
    }

    /// Goes to `other` unless arrays with the prototype `proto` are what a loop gets its values from without an iterator.
    fn walks(&mut self, proto: Value, other: Block) {
        let walk = self.of_context(I64, MachineCtx::WALK);
        let now = self.changes();
        let [known, changes] = [Walk::PROTO, Walk::CHANGES].map(|at| self.load(I64, walk, at));
        let (proto, changes) = (self.b.ins().bxor(proto, known), self.b.ins().bxor(changes, now));
        let either = self.b.ins().bor(proto, changes);
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, either, 0);
        // Only then the cell is still one.
        self.need(same, other);
        let [cell, next] = [Walk::CELL, Walk::NEXT].map(|at| self.load(I64, walk, at));
        let there = self.load(I64, cell, 0);
        let same = self.b.ins().icmp(IntCC::Equal, there, next);
        self.need(same, other);
    }

    /// The property that the instruction is for of the prototype of the object in register `x`, if it is known where that is, or goes to `other`.
    fn inherited(&mut self, x: usize, other: Block) -> Value {
        let (home, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        self.class(home, Layout::OBJECT_PLAIN_BIT, other);
        let proto = self.reference(home, Layout::OBJECT_PROTO, other);
        let word = self.b.ins().bor_imm_s(proto, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        if let Some(word) = self.near(word, other) {
            return word;
        }
        self.b.ins().jump(other, &[]);
        let never = self.cold();
        self.b.switch_to_block(never);
        self.bits(ValueBits::UNDEFINED)
    }

    /// The address of element `y` of the typed array of `kind` in register `x`, or goes to `other`.
    fn number_at(&mut self, x: usize, y: usize, kind: ElementKind, other: Block) -> Option<Value> {
        // Read before the common case parts from the others, so that it is there after both.
        let (i, whole) = self.index(y);
        let view = self.view(x, kind, other)?;
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        let length = self.load(I64, view, Views::LENGTH);
        let within = self.b.ins().icmp(IntCC::UnsignedLessThan, i, length);
        self.need(within, other);
        let bytes = self.load(I64, view, Views::BYTES);
        let at = self.b.ins().ishl_imm_u(i, i64::from(kind.size().trailing_zeros()));
        Some(self.b.ins().iadd(bytes, at))
    }

    /// The place among [`Views`] that is for the object at the address `object`.
    fn view_of(&mut self, object: Value) -> Option<Value> {
        self.view_at(object, 0)
    }

    /// The place that is for the object at the address `object`, or with [`Views::SECOND`] the one it goes to when another takes that.
    fn view_at(&mut self, object: Value, bit: usize) -> Option<Value> {
        let views = self.of_context(I64, MachineCtx::VIEWS);
        let [a, b] = Views::SHIFTS.map(|n| self.b.ins().ushr_imm_u(object, i64::from(n)));
        let place = self.b.ins().bxor(a, b);
        let place = self.b.ins().band_imm_s(place, i64::try_from(Views::SIZE - 1).ok()?);
        let place = if bit == 0 { place } else { self.b.ins().bxor_imm_s(place, i64::try_from(bit).ok()?) };
        let place = self.b.ins().ishl_imm_u(place, i64::from(Views::VIEW.trailing_zeros()));
        Some(self.b.ins().iadd(views, place))
    }

    /// Goes to `other` unless `view` is that of the object at the address `object`.
    fn view_is(&mut self, view: Value, object: Value, other: Block) {
        let moves = self.of_context(I64, MachineCtx::MOVES);
        let moves = self.load(I64, moves, 0);
        for (offset, want) in [(Views::OBJECT, object), (Views::MOVES, moves)] {
            let has = self.load(I64, view, offset);
            let same = self.b.ins().icmp(IntCC::Equal, has, want);
            self.need(same, other);
        }
    }

    /// Of a debug build: ends the program if `view`, which was found before, is another object's than `word`'s by now, or the elements may be elsewhere.
    fn prove_view(&mut self, view: Value, word: Value) {
        self.prove(|s| {
            let object = s.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
            let moves = s.of_context(I64, MachineCtx::MOVES);
            let now = s.load(I64, moves, 0);
            let [of, then] = [Views::OBJECT, Views::MOVES].map(|at| s.load(I64, view, at));
            let [of, then] = [(of, object), (then, now)].map(|(has, want)| s.b.ins().icmp(IntCC::Equal, has, want));
            s.b.ins().band(of, then)
        });
    }

    /// Where the typed array of `kind` in register `x` is among [`Views`], or goes to `other`. Within a loop it is looked for once.
    fn view(&mut self, x: usize, kind: ElementKind, other: Block) -> Option<Value> {
        let kept = self.views.get(&(self.copies.of(x), kind as u8)).copied();
        let word = self.word(x);
        let found = kept.map(|kept| {
            let (found, look) = (self.block(), self.cold());
            self.b.append_block_param(found, I64);
            let [last, view] = kept.map(|var| self.b.use_var(var));
            let same = self.b.ins().icmp(IntCC::Equal, last, word);
            self.b.ins().brif(same, found, &[BlockArg::Value(view)], look, &[]);
            self.b.switch_to_block(look);
            found
        });
        let object = self.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        if self.known(x).tag != Some(tag(ValueTag::OBJECT)) {
            let is = self.is_address(object);
            self.need(is, other);
        }
        let view = self.view_of(object)?;
        let (there, beside, anew) = (self.block(), self.cold(), self.cold());
        self.b.append_block_param(there, I64);
        self.view_is(view, object, beside);
        self.b.ins().jump(there, &[BlockArg::Value(view)]);
        self.b.switch_to_block(beside);
        // Some instructions meet plain arrays in turns with these, which have no place to look for.
        self.unless_list(object, other);
        let second = self.view_at(object, Views::SECOND)?;
        self.view_is(second, object, anew);
        self.b.ins().jump(there, &[BlockArg::Value(second)]);
        self.b.switch_to_block(anew);
        // Others took both places, or objects have moved. It says nothing about what the instruction meets.
        let helper = self.helper(Helpers::VIEW);
        let is = self.native(self.answer, helper, word, Some(word));
        self.forget_views();
        self.need(is, other);
        self.b.ins().jump(there, &[BlockArg::Value(view)]);
        self.b.switch_to_block(there);
        let view = self.b.block_params(there)[0];
        let has = self.load(I64, view, Views::KIND);
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, has, i64::from(kind as u8));
        self.need(same, other);
        let (Some(found), Some(kept)) = (found, kept) else { return Some(view) };
        self.b.ins().jump(found, &[BlockArg::Value(view)]);
        self.b.switch_to_block(found);
        let view = self.b.block_params(found)[0];
        self.prove_view(view, word);
        self.b.def_var(kept[0], word);
        self.b.def_var(kept[1], view);
        Some(view)
    }

    /// The number of `kind` at the address `at`: as it is there, or if that is an integer, one of 32 bits, and as the engine has numbers.
    fn number_from(&mut self, at: Value, kind: ElementKind) -> (Value, Value) {
        let flags = MemFlagsData::trusted();
        let ins = self.b.ins();
        let there = match kind {
            ElementKind::Int8 => ins.sload8(I32, flags, at, 0),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => ins.uload8(I32, flags, at, 0),
            ElementKind::Int16 => ins.sload16(I32, flags, at, 0),
            ElementKind::Uint16 => ins.uload16(I32, flags, at, 0),
            ElementKind::Float32 => ins.load(F32, flags, at, 0),
            ElementKind::Float64 => ins.load(F64, flags, at, 0),
            _ => ins.load(I32, flags, at, 0),
        };
        let float = match kind {
            ElementKind::Float64 => there,
            ElementKind::Float32 => self.b.ins().fpromote(F64, there),
            ElementKind::Uint32 => self.b.ins().fcvt_from_uint(F64, there),
            _ => self.b.ins().fcvt_from_sint(F64, there),
        };
        (there, float)
    }

    /// Reads element `y` of `x`, whatever kind of typed array it is, or a plain array, into the memory of register `d` and goes to the block it gives.
    /// The current block is then where nothing is done yet. Functions for lists of numbers get many kinds, and an instruction only knows of one.
    fn get_mixed(&mut self, d: usize, x: usize, y: usize) -> Option<Block> {
        const KINDS: [ElementKind; 8] = [
            ElementKind::Float32,
            ElementKind::Int16,
            ElementKind::Uint8,
            ElementKind::Uint16,
            ElementKind::Int8,
            ElementKind::Float64,
            ElementKind::Uint32,
            ElementKind::Int32,
        ];
        let (plain, slow, got) = (self.cold(), self.cold(), self.cold());
        let before = self.state();
        let (i, whole) = self.index(y);
        let word = self.word(x);
        if let Some(whole) = whole {
            self.need(whole, slow);
        }
        let object = self.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(object);
        self.need(is, slow);
        self.unless_list(object, plain);
        let view = self.view_of(object)?;
        self.view_is(view, object, plain);
        let length = self.load(I64, view, Views::LENGTH);
        let within = self.b.ins().icmp(IntCC::UnsignedLessThan, i, length);
        self.need(within, slow);
        let (bytes, is) = (self.load(I64, view, Views::BYTES), self.load(I64, view, Views::KIND));
        for kind in KINDS {
            let (this, next) = (self.cold(), self.cold());
            let same = self.b.ins().icmp_imm_s(IntCC::Equal, is, i64::from(kind as u8));
            self.b.ins().brif(same, this, &[], next, &[]);
            self.b.switch_to_block(this);
            let at = self.b.ins().ishl_imm_u(i, i64::from(kind.size().trailing_zeros()));
            let at = self.b.ins().iadd(bytes, at);
            let (_, float) = self.number_from(at, kind);
            if matches!(kind, ElementKind::Float32 | ElementKind::Float64) {
                let number = self.ordered(float);
                self.need(number, slow);
            }
            self.store(float, self.window, d * 8);
            self.b.ins().jump(got, &[]);
            self.b.switch_to_block(next);
        }
        self.b.ins().jump(slow, &[]);
        self.b.switch_to_block(plain);
        let place = self.element_at(x, i, false, Use::Read, slow)?.0;
        let word = self.load(I64, place, Layout::STORE_CELLS);
        self.store(word, self.window, d * 8);
        self.b.ins().jump(got, &[]);
        self.b.switch_to_block(slow);
        self.restore(before);
        Some(got)
    }

    /// Reads a number from a typed array of `kind`.
    fn get_number(&mut self, op: Op, d: usize, x: usize, y: usize, kind: ElementKind) -> Option<()> {
        let ask = self.cold();
        let at = self.number_at(x, y, kind, ask)?;
        let (int, float) = self.number_from(at, kind);
        if matches!(kind, ElementKind::Float32 | ElementKind::Float64) {
            // Its bits could be those of another value.
            let number = self.ordered(float);
            self.need(number, ask);
        }
        let done = self.block();
        let out = self.b.append_block_param(done, F64);
        let whole = !matches!(kind, ElementKind::Float32 | ElementKind::Float64);
        let low = whole.then(|| (self.b.append_block_param(done, I32), self.b.append_block_param(done, I8)));
        self.store(float, self.window, d * 8);
        let mut args = vec![BlockArg::Value(float)];
        if whole {
            let yes = self.b.ins().iconst(I8, 1);
            args.extend([BlockArg::Value(int), BlockArg::Value(yes)]);
        }
        self.b.ins().jump(done, &args);
        self.b.switch_to_block(ask);
        let number = self.sticks();
        if number {
            self.leave(op);
        } else {
            let got = self.get_mixed(d, x, y)?;
            let far = self.cold();
            let word = self.keyed(x, y, far);
            self.store(word, self.window, d * 8);
            self.b.ins().jump(got, &[]);
            self.b.switch_to_block(far);
            self.step(op);
            self.moved();
            self.b.ins().jump(got, &[]);
            self.b.switch_to_block(got);
            let other = self.load(F64, self.window, d * 8);
            let mut args = vec![BlockArg::Value(other)];
            if whole {
                let (wide, is) = self.integer(other);
                let low = self.b.ins().ireduce(I32, wide);
                args.extend([BlockArg::Value(low), BlockArg::Value(is)]);
            }
            self.b.ins().jump(done, &args);
        }
        self.b.switch_to_block(done);
        // Those without a sign may be too large for one with a sign.
        let int = low.filter(|_| number && kind != ElementKind::Uint32).map(|(int, _)| int);
        self.known.insert(d, Known { float: Some(out), int, low, number, ..Known::default() });
        Some(())
    }

    /// Register `r` as the nearest number from 0 to 255, the even one of two, and whether it is a number, if that is not known.
    fn clamped(&mut self, r: usize) -> (Value, Option<Value>) {
        if let Some(int) = self.known(r).int {
            let (least, most) = (self.int(0), self.int(255));
            let int = self.b.ins().smax(int, least);
            return (self.b.ins().smin(int, most), None);
        }
        let float = self.float(r);
        // Asked for also where it is known to be a number, which may be NaN.
        let is = self.ordered(float);
        let mut within = float;
        for (cc, bound) in [(FloatCC::GreaterThan, 0.0), (FloatCC::LessThan, 255.0)] {
            let bound = self.b.ins().f64const(bound);
            let inside = self.b.ins().fcmp(cc, within, bound);
            within = self.b.ins().select(inside, within, bound);
        }
        // From here on the distance of two numbers is 1: the addition rounds, and the lowest bits are the integer.
        let far = self.b.ins().f64const(2f64.powi(52));
        let sum = self.b.ins().fadd(within, far);
        let bits = self.b.ins().bitcast(I64, MemFlagsData::new(), sum);
        (self.b.ins().ireduce(I32, bits), Some(is))
    }

    /// Writes register `d` to a typed array of `kind`.
    fn set_number(&mut self, op: Op, d: usize, x: usize, y: usize, kind: ElementKind) -> Option<()> {
        let (other, ask, done) = (self.cold(), self.cold(), self.block());
        let floating = matches!(kind, ElementKind::Float32 | ElementKind::Float64);
        let (value, is) = if kind == ElementKind::Uint8Clamped {
            self.clamped(d)
        } else if floating {
            let float = self.float(d);
            let is = (!self.known(d).number).then(|| self.ordered(float));
            (float, is)
        } else {
            (self.float(d), None)
        };
        let at = self.number_at(x, y, kind, other)?;
        let value = if floating || kind == ElementKind::Uint8Clamped { value } else { self.low(d, other).0 };
        if let Some(is) = is {
            self.need(is, other);
        }
        let value = if kind == ElementKind::Float32 { self.b.ins().fdemote(F32, value) } else { value };
        let flags = MemFlagsData::trusted();
        match kind.size() {
            1 => self.b.ins().istore8(flags, value, at, 0),
            2 => self.b.ins().istore16(flags, value, at, 0),
            _ => self.b.ins().store(flags, value, at, 0),
        };
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(other);
        // As in `get_number`.
        if Layout::PLAIN_WRITES {
            let before = self.state();
            let word = self.word(d);
            let place = self.element(x, y, Use::Write, ask)?;
            self.restore(before);
            self.store(word, place, Layout::STORE_CELLS);
            self.b.ins().jump(done, &[]);
        } else {
            self.b.ins().jump(ask, &[]);
        }
        let ask = self.set_keyed([d, x, y], false, ask, done);
        self.b.switch_to_block(done);
        self.word_or_ask(op, None, None, ask);
        Some(())
    }

    /// The element or property of the object in register `x` for the key in `y` by way of the executor, or goes to `ask` if it takes the interpreter to get it.
    fn keyed(&mut self, x: usize, y: usize, ask: Block) -> Value {
        // From where the interpreter would take them: control comes from several places, and what is known of the registers is not so for all.
        let [object, key] = [x, y].map(|r| self.load(I64, self.window, r * 8));
        // Where a typed array is something new, the interpreter notes that, and the next machine code reads its numbers by itself.
        let new = self.inner.is_none() && self.source.trusts(self.pc) && self.source.kind(self.pc).is_none();
        let helper = self.helper(if new { Helpers::KEYED_OTHER } else { Helpers::KEYED });
        let word = self.native(self.answer, helper, object, Some(key));
        self.forget_views();
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(there, ask);
        word
    }

    /// Makes the block `from` ask `helper` for what the values in registers `x` and `y` give, and go to `found` with that. Gives the block that control goes to
    /// if it takes the interpreter to find out.
    fn by_executor(&mut self, helper: usize, [x, y]: [usize; 2], from: Block, found: Block) -> Block {
        self.b.switch_to_block(from);
        // As in `keyed`.
        let [x, y] = [x, y].map(|r| self.load(I64, self.window, r * 8));
        let helper = self.helper(helper);
        let word = self.native(self.answer, helper, x, Some(y));
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        let ask = self.cold();
        self.b.ins().brif(there, found, &[BlockArg::Value(word)], ask, &[]);
        ask
    }

    /// Makes the block `from` store what is in register `d` for the key in `y` in the object in `x` by way of the executor, and go on at `done`. Gives the
    /// block that control goes to if it takes the interpreter to do that.
    fn set_keyed(&mut self, [d, x, y]: [usize; 3], literal: bool, from: Block, done: Block) -> Block {
        let slowly = self.cold();
        self.set_keyed_split([d, x, y], literal, Some(from), slowly, done)
    }

    /// Sanderling: split slow path for `Op::SetKeyed`: `append` (when given) tries [`Self::append`]
    /// first and falls through to `slowly`, while `slowly` calls [`Helpers::SET_KEYED`] directly
    /// (skipping `Launcher::append` for string/private/non-append keys).
    fn set_keyed_split(&mut self, [d, x, y]: [usize; 3], literal: bool, append: Option<Block>, slowly: Block, done: Block) -> Block {
        let Some(places) = Helpers::set_places(d, x).filter(|_| !self.sticks()) else {
            if let Some(append) = append {
                self.b.switch_to_block(append);
                self.b.ins().jump(slowly, &[]);
            }
            return slowly;
        };
        if let Some(append) = append {
            self.b.switch_to_block(append);
            if Layout::PLAIN_WRITES {
                let (places, key) = (self.b.ins().iconst(I32, i64::from(places)), self.b.ins().iconst(I64, i64::try_from(y).unwrap_or(0)));
                // Most often it is the next element of a list.
                let made = self.append(places, key);
                self.b.ins().brif(made, done, &[], slowly, &[]);
            } else {
                self.b.ins().jump(slowly, &[]);
            }
        }
        if literal {
            // What the others do is an assignment, which asks what the list inherits from.
            return slowly;
        }
        self.b.switch_to_block(slowly);
        let (places, key) = (self.b.ins().iconst(I32, i64::from(places)), self.b.ins().iconst(I64, i64::try_from(y).unwrap_or(0)));
        let helper = self.helper(Helpers::SET_KEYED);
        let call = self.b.ins().call_indirect(self.next, helper, &[self.ctx, places, self.window, key]);
        let made = self.b.inst_results(call)[0];
        self.forget_views();
        self.moved();
        let ask = self.cold();
        self.b.ins().brif(made, done, &[], ask, &[]);
        ask
    }

    /// See [`append`].
    fn append(&mut self, places: Value, at: Value) -> Value {
        let to = self.of_context(I64, MachineCtx::APPEND);
        let call = self.b.ins().call_indirect(self.next, to, &[self.ctx, places, self.window, at]);
        // The next elements are read from where they are then.
        self.seen.values_mut().for_each(|seen| (seen.list, seen.open, seen.store) = (None, false, None));
        self.b.inst_results(call)[0]
    }

    /// The kinds of numbers that elements are read and written as here.
    fn numbers(kind: ElementKind) -> bool {
        !kind.is_bigint() && kind != ElementKind::Float16
    }

    /// Has `which` of the functions that the context has for that make a call, and puts the result in register `ret`.
    fn call_window(&mut self, which: usize, win: u16, argc: u16, ret: u16) {
        let from = if which == MachineCtx::GETTER { argc } else { win };
        let argc = self.b.ins().iconst(I32, i64::from(argc));
        self.call_given(which, win, argc, from, ret);
    }

    /// As `call_window`, for a number of arguments that is known when it runs. The called function's window is at `from`.
    fn call_given(&mut self, which: usize, win: u16, argc: Value, from: u16, ret: u16) {
        let win = self.b.ins().iconst(I32, i64::from(win));
        self.call_of(which, win, argc, from, ret);
    }

    fn call_of(&mut self, which: usize, win: Value, argc: Value, from: u16, ret: u16) {
        self.open();
        let to = self.of_context(I64, which);
        let [pc, into] = [self.pc, usize::from(ret)].map(|n| self.b.ins().iconst(I32, i64::try_from(n).unwrap_or(0)));
        let call = self.b.ins().call_indirect(self.caller, to, &[self.ctx, pc, win, argc, into]);
        self.returned(call, from, ret);
    }

    /// The function of a window at `from` returned from `call`.
    fn returned(&mut self, call: ir::Inst, from: u16, ret: u16) {
        let &[status, word] = self.b.inst_results(call) else { unreachable!("its two results") };
        self.stay(status);
        let theirs = self.b.ins().get_pinned_reg(I64);
        let first = self.first();
        let window = self.b.ins().iadd_imm_s(theirs, -i64::try_from(first + usize::from(from)).unwrap_or(0) * 8);
        self.b.ins().set_pinned_reg(window);
        self.store(word, window, (first + usize::from(ret)) * 8);
        self.close_frames();
        self.forget_views();
    }

    /// As `call_window`, after which only the registers before it are known.
    fn call_other(&mut self, which: usize, win: u16, argc: u16, ret: u16) {
        self.call_window(which, win, argc, ret);
        self.find_window();
        let first = self.first();
        self.forget_from(first + usize::from(win), first + usize::from(ret));
    }

    /// The instructions of the functions that the call at hand went to before, one after the other, if they can be here: then what comes next is for any
    /// other.
    fn merge(&mut self, win: usize, argc: usize, ret: usize) -> Option<()> {
        self.merge_all(win, argc, ret).map(drop)
    }

    /// As [`Self::merge`]. Says whether what goes on after it is only for functions that the call did not go to so far, and `op` can be left to the interpreter
    /// from its start: then what is known of objects before the call is known after it too, as far as the merged functions keep it.
    fn merge_all(&mut self, win: usize, argc: usize, ret: usize) -> Option<bool> {
        let all = self.merged.get(&(self.which, self.pc));
        // What a bound function is bound to is in the window by then.
        let mut only = self.source.trusts(self.pc) && all.is_some_and(|all| all.iter().all(|(_, merged)| !merged.called.bound));
        for i in 0..all.map_or(0, Vec::len) {
            only &= self.merge_one(i, win, argc, ret)?;
        }
        Some(only)
    }

    /// As [`Self::merge`], for one of the functions.
    fn merge_one(&mut self, i: usize, win: usize, argc: usize, ret: usize) -> Option<bool> {
        let (number, Merged { called: Called { source, bound, .. }, number: which, .. }) = self.merged[&(self.which, self.pc)][i];
        let params = usize::from(source.code.params);
        let registers = usize::from(source.code.registers).max(2 + params);
        if !self.fits(win + registers) {
            self.be_sure(win);
            return Some(false);
        }
        let mut shape = Shape::new(source, false)?;
        let (other, again) = (self.cold(), self.cold());
        if *bound {
            self.unbind(win);
        }
        // Read before the first way to `other`, where it is known too.
        let word = self.word(win);
        if source.wraps_this
            && let (_, Some(is)) = self.address(win + 1, ValueTag::OBJECT)
        {
            // Another value it would have to be made one from.
            self.be_sure(win);
            self.need(is, other);
        }
        let sites = self.b.ins().load(I64, MemFlagsData::trusted(), self.prepared, offset(CallLayout::SITES));
        let site = self.b.ins().iadd_imm_s(sites, i64::try_from(number * Site::SIZE).ok()?);
        // The same function as the last time, or else another that has the same code.
        let last = self.load(I64, site, Site::CALLEE);
        let (it, same, another) = (self.block(), self.block(), self.cold());
        let closure = self.b.append_block_param(it, I64);
        let is = self.b.ins().icmp(IntCC::Equal, word, last);
        self.b.ins().brif(is, same, &[], another, &[]);
        self.b.switch_to_block(same);
        let there = self.load(I64, site, Site::CLOSURE);
        self.b.ins().jump(it, &[BlockArg::Value(there)]);
        self.b.switch_to_block(another);
        self.be_sure(win);
        let (object, is) = self.address(win, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, other);
        }
        let call = self.reference(object, Layout::OBJECT_CALL, other);
        let kind = self.load(I8, call, 0);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_CLOSURE_TAG));
        self.need(is, other);
        let its = self.b.ins().iadd_imm_s(call, i64::try_from(Layout::FAST_CLOSURE).ok()?);
        let (code, want) = (self.load(I64, its, Layout::CLOSURE_CODE), self.load(I64, site, Site::CODE));
        let same = self.b.ins().icmp(IntCC::Equal, code, want);
        self.need(same, again);
        let (then, now) = (self.load(I64, site, Site::GENERATION), self.of_context(I64, MachineCtx::GENERATION));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, again);
        self.b.ins().jump(it, &[BlockArg::Value(its)]);
        self.b.switch_to_block(it);
        let (before, window) = (self.state(), self.window);
        let (ics, strings) = (self.load(I64, site, Site::ICS), self.load(I64, site, Site::STRINGS));
        let data = self.load(I64, site, Site::DATA);
        let depth = self.inner.map_or(0, |outer| outer.depth) + 1;
        let inner = Inner { win, site: number, depth, ics, strings, data, closure, ret, construct: self.source.code.insns[self.pc].op() == Some(Op::Construct), top: win + registers, end: self.block(), apart: self.cold() };
        let pc = self.b.append_block_param(inner.apart, I32);
        self.b.append_block_param(inner.end, I64);
        self.known.insert(win, Known { tag: Some(tag(ValueTag::OBJECT)), word: Some(word), ..Known::default() });
        if source.wraps_this {
            self.known.entry(win + 1).or_default().tag = Some(tag(ValueTag::OBJECT));
        }
        let (from, to) = (win + 2 + argc.min(params), win + registers);
        self.fill(from, to);
        self.known.extend((from..to).map(|r| (r, Known::constant(ValueBits::UNDEFINED))));
        let at = shape.starts.iter().map(|&pc| (pc, self.b.create_block())).collect();
        let arrived = std::mem::take(&mut self.arrived);
        let above = self.above.len();
        self.above.extend(self.views.values().map(|&[word, _]| word).chain(self.globals.values().copied()));
        let outer = (self.source, self.pc, std::mem::take(&mut self.copies), std::mem::take(&mut self.views), std::mem::take(&mut self.globals), self.facts.clone());
        std::mem::swap(&mut self.shape, &mut shape);
        let outer_at = std::mem::replace(&mut self.at, at);
        self.source = source;
        let outer_inner = self.inner.replace(inner);
        self.outer.extend(outer_inner);
        let outer_which = std::mem::replace(&mut self.which, which);
        let opened = std::mem::replace(&mut self.opened, false);
        let done = self.goto(0).and_then(|()| self.body());
        let returned = std::mem::replace(&mut self.arrived, arrived).remove(&RETURNED);
        self.inner = outer_inner;
        if outer_inner.is_some() {
            self.outer.pop();
        }
        self.which = outer_which;
        self.at = outer_at;
        self.shape = shape;
        (self.source, self.pc, self.copies, self.views, self.globals, self.facts) = outer;
        self.above.truncate(above);
        done?;

        for (block, apart, pc) in std::mem::take(&mut self.after) {
            self.b.switch_to_block(block);
            let pc = self.b.ins().iconst(I32, i64::try_from(pc).ok()?);
            self.b.ins().jump(apart, &[BlockArg::Value(pc)]);
        }
        self.b.switch_to_block(inner.end);
        // A function that is merged itself has registers that nobody looks after unless it runs: a collection in it must not meet what an earlier call left in
        // those of the window, where all that was to be written since is of no use now. Beyond them nobody looks before the next call.
        let above = self.inner.map_or(win, |outer| outer.top.max(win));
        self.marks.over.push((inner.end, offset(above * 8), offset(ret * 8)));
        self.find_window();
        if (win..above).contains(&ret) {
            self.fill(win, ret);
            self.fill(ret + 1, above);
        } else {
            self.fill(win, above);
        }
        self.restore(returned.unwrap_or_default());
        // What was in the window is of no use to anybody.
        self.known.retain(|&r, _| r < win || r == ret);
        let word = self.b.block_params(inner.end)[0];
        self.known.entry(ret).or_default().word = Some(word);
        if self.opened {
            self.forget_views();
        } else {
            self.forget_globals();
        }
        self.opened |= opened;
        self.goto(self.pc + 1)?;
        self.window = window;
        self.b.switch_to_block(inner.apart);
        let helper = self.helper(Helpers::APART);
        let which = self.b.ins().iconst(I32, i64::try_from(number).ok()?);
        self.native(self.leave, helper, pc, Some(which));
        self.b.ins().jump(self.exit, &[]);
        // It is another function, or a collection made the site forget.
        self.b.switch_to_block(again);
        let (then, now) = (self.load(I64, site, Site::GENERATION), self.of_context(I64, MachineCtx::GENERATION));
        let look = self.cold();
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.b.ins().brif(same, other, &[], look, &[]);
        self.b.switch_to_block(look);
        let helper = self.helper(Helpers::SITE);
        let [number, first] = [number, win].map(|n| self.b.ins().iconst(I32, i64::try_from(n).unwrap_or(0)));
        self.native(self.leave, helper, number, Some(first));
        self.b.ins().jump(other, &[]);
        self.b.switch_to_block(other);
        self.restore(before);
        Some(true)
    }

    /// Has the value in register `x` be one that a script can have, if nobody looked yet.
    fn be_sure(&mut self, x: usize) {
        let Some(ask) = self.unsure.take() else { return };
        const { assert!(Reaches::NOTHING >> ValueBits::TAG_SHIFT == tag(ValueTag::LAZY)) };
        let (word, not, sure) = (self.word(x), self.cold(), self.more());
        self.data(word, not);
        self.b.ins().jump(sure, &[]);
        // No register may keep it: a collection looks at them all.
        self.b.switch_to_block(not);
        let none = self.bits(ValueBits::UNDEFINED);
        self.store(none, self.window, x * 8);
        self.b.ins().jump(ask, &[]);
        self.b.switch_to_block(sure);
    }

    /// If what is called with the window at `win` is a bound function without arguments of its own, puts what that calls and its `this` there: from
    /// then on it is a call of that.
    fn unbind(&mut self, win: usize) {
        let as_is = self.block();
        let (object, is) = self.address(win, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, as_is);
        }
        let call = self.reference(object, Layout::OBJECT_CALL, as_is);
        let kind = self.load(I8, call, 0);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_BOUND_TAG));
        self.need(is, as_is);
        for (r, offset) in [win, win + 1].into_iter().zip(Layout::FAST_BOUND) {
            let word = self.load(I64, call, offset);
            self.store(word, self.window, r * 8);
        }
        self.b.ins().jump(as_is, &[]);
        self.b.switch_to_block(as_is);
        for r in [win, win + 1] {
            self.known.remove(&r);
        }
    }

    /// Calls the method that the last call found, if it is still there. Says whether what comes next can be reached from here.
    fn call_named(&mut self, w: Insn) -> Option<bool> {
        if let Some(what) = Self::of_math(self.source, self.pc, w) {
            return self.math(w, what).map(|()| true);
        }
        let win = self.first() + usize::from(w.b());
        let ask = self.cold();
        // If it is the function that was merged, it is no accessor.
        let merged = self.merged.get(&(self.which, self.pc)).is_some_and(|all| all.iter().all(|(_, merged)| !merged.called.bound));
        self.raw = merged && self.source.trusts(self.pc) && !Self::is_char_code(self.source, self.pc, w);
        let word = self.find(win + 1, ask);
        self.unsure = std::mem::take(&mut self.raw).then_some(ask);
        self.put(win, word, Known { word: Some(word), ..Known::default() });
        if Self::is_char_code(self.source, self.pc, w) {
            let other = self.cold();
            let before = self.state();
            self.char_code(w, word, win, other)?;
            self.b.switch_to_block(other);
            self.restore(before);
            if self.inner.is_some() && !self.frames {
                self.b.ins().jump(ask, &[]);
                self.b.switch_to_block(ask);
                self.call(Op::CallNamed);
                // What goes on has the number there, not the function.
                self.forget_from(win, win);
                return Some(true);
            }
        }
        if let Some(asks) = self.only_asks(w) {
            let other = self.cold();
            let before = self.state();
            self.ask_map(w, asks, word, win, other)?;
            self.b.switch_to_block(other);
            self.find_window();
            self.restore(before);
        } else if self.takes_quick(w) {
            let other = self.cold();
            let before = self.state();
            self.quick(w, word, win, other)?;
            self.b.switch_to_block(other);
            self.find_window();
            self.restore(before);
        }
        self.call_or_ask(Op::CallNamed, w, ask)
    }

    /// The global variable that the instruction is for; goes to `ask` if it takes the interpreter to get it.
    fn global(&mut self, ask: Block) -> Value {
        if let Some(inner) = self.inner {
            let (other, found) = (self.cold(), self.block());
            let out = self.b.append_block_param(found, I64);
            if let Some(word) = self.global_at(inner.data, other) {
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
            } else {
                self.b.ins().jump(other, &[]);
            }
            self.b.switch_to_block(other);
            let helper = self.helper(Helpers::GLOBAL_OF);
            let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
            let word = self.native(self.find, helper, pc, Some(inner.data));
            let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
            self.need(there, ask);
            self.b.ins().jump(found, &[BlockArg::Value(word)]);
            self.b.switch_to_block(found);
            return out;
        }
        let kept = self.source.code.insns[self.pc];
        let kept = self.globals.get(&(kept.imm32() as usize)).copied().filter(|_| kept.op() == Some(Op::LoadGlobal));
        let found = kept.map(|kept| {
            let (found, look) = (self.block(), self.block());
            self.b.append_block_param(found, I64);
            let word = self.b.use_var(kept);
            let none = self.b.ins().icmp_imm_s(IntCC::Equal, word, NO_VALUE);
            self.b.ins().brif(none, look, &[], found, &[BlockArg::Value(word)]);
            self.b.switch_to_block(look);
            found
        });
        let (other, there) = (self.cold(), self.block());
        let out = self.b.append_block_param(there, I64);
        if let Some(word) = self.global_at(self.prepared, other) {
            self.b.ins().jump(there, &[BlockArg::Value(word)]);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(other);
        let helper = self.helper(Helpers::GLOBAL);
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).unwrap_or(0));
        let word = self.native(self.import, helper, pc, None);
        let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(some, ask);
        self.b.ins().jump(there, &[BlockArg::Value(word)]);
        self.b.switch_to_block(there);
        let word = out;
        let (Some(found), Some(kept)) = (found, kept) else { return word };
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        let word = self.b.block_params(found)[0];
        self.b.def_var(kept, word);
        word
    }

    /// The value of the global variable that the instruction with the data `prepared` is for, from where it was the last time; goes to `other` if
    /// something changed since then.
    fn global_at(&mut self, prepared: Value, other: Block) -> Option<Value> {
        let place = self.global_place(prepared, false, other)?;
        Some(self.load(I64, place, 0))
    }

    /// Where the value of that variable is, which can be written if it is to be.
    fn global_place(&mut self, prepared: Value, write: bool, other: Block) -> Option<Value> {
        let at = self.source.cache(self.pc)? as usize * GlobalLayout::SIZE;
        let globals = self.load(I64, prepared, CallLayout::GLOBALS);
        let now = self.of_context(I64, MachineCtx::GLOBALS);
        let (then, now) = (self.load(I64, globals, at + GlobalLayout::NOW), self.load(I64, now, 0));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, other);
        let (then, now) = (self.load(I64, globals, at + GlobalLayout::REALM), self.of_context(I64, MachineCtx::SCOPE));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, other);
        if write {
            let writable = self.load(I8, globals, at + GlobalLayout::WRITABLE);
            self.need(writable, other);
        }
        Some(self.load(I64, globals, at + GlobalLayout::PLACE))
    }

    /// The import that the instruction is for; goes to `ask` if it takes the interpreter to get it.
    fn import(&mut self, ask: Block) -> Option<Value> {
        let at = self.source.cache(self.pc)? as usize * Import::SIZE;
        let (other, found) = (self.cold(), self.block());
        let out = self.b.append_block_param(found, I64);
        let prepared = self.inner.map_or(self.prepared, |inner| inner.data);
        let imports = self.load(I64, prepared, CallLayout::IMPORTS);
        let (then, now) = (self.load(I64, imports, at + Import::GENERATION), self.of_context(I64, MachineCtx::GENERATION));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, other);
        let place = self.load(I64, imports, at + Import::PLACE);
        let word = self.load(I64, place, 0);
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(other);
        let helper = self.helper(Helpers::IMPORT);
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).ok()?);
        self.open();
        let word = self.native(self.import, helper, pc, None);
        self.close();
        self.b.ins().jump(found, &[BlockArg::Value(word)]);
        self.b.switch_to_block(found);
        let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, out, ValueBits::UNINIT.cast_signed());
        self.need(there, ask);
        Some(out)
    }

    /// Calls what was found for `op` and put in its window; from `ask` the interpreter does all of it. Says whether what comes next can be
    /// reached from here.
    fn call_or_ask(&mut self, op: Op, w: Insn, ask: Block) -> Option<bool> {
        let next = self.block();
        let win = self.first() + usize::from(w.b());
        self.unname();
        if self.merge_all(win, usize::from(w.a()), win)? {
            self.b.ins().jump(ask, &[]);
            self.b.switch_to_block(ask);
            self.find_window();
            self.leave(op);
            return Some(false);
        }
        self.call_function(w, w.b());
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(ask);
        self.find_window();
        self.unname();
        if self.sticks() {
            self.leave(op);
        } else {
            // Sites that met many things come here often.
            self.step(op);
            self.b.ins().jump(next, &[]);
        }
        self.b.switch_to_block(next);
        self.find_window();
        self.forget_from(win, win);
        Some(true)
    }

    /// Sanderling: loads the address of the portable [`Direct`] slot for `self.pc` from
    /// `prepared + CallLayout::DIRECTS` (zero raw heap pointers baked into machine code).
    fn direct_call(&mut self) -> Option<Value> {
        let pc = u32::try_from(self.pc).ok()?;
        let at = self.shape.directs.binary_search(&pc).ok()?;
        let byte_offset = i64::try_from(at.checked_mul(Direct::SIZE)?).ok()?;
        let data = self.inner.map_or(self.prepared, |inner| inner.data);
        let directs = self.load(I64, data, CallLayout::DIRECTS);
        Some(if byte_offset == 0 { directs } else { self.b.ins().iadd_imm_s(directs, byte_offset) })
    }

    /// Calls what is in the first register of the window of the call `w`, and puts the result in register `ret`.
    fn call_function(&mut self, w: Insn, ret: u16) {
        // Sanderling: use portable `ExecutionData::directs` for non-native call sites so shelf-cached
        // code bypasses `Launcher::call` and `Callees` probing just like `trusts` code.
        if self.source.native(self.pc).is_none()
            && let Some(call) = self.direct_call()
        {
            self.open();
            let to = self.of_context(I64, MachineCtx::DIRECT);
            let call = self.b.ins().call_indirect(self.seeker, to, &[self.ctx, call]);
            self.returned(call, w.b(), ret);
            return;
        }
        self.call_window(MachineCtx::CALL, w.b(), w.a(), ret);
    }

    /// A call one of whose arguments is spread, or that passes on arguments of this one.
    fn call_spread(&mut self, op: Op, w: Insn) {
        let count = match op {
            Op::ConstructForward => Helpers::FORWARDS,
            Op::CallArguments | Op::ConstructArguments => u32::from(w.a()) | Helpers::GIVEN,
            Op::ApplyArguments => u32::from(w.a()) | Helpers::GIVEN | Helpers::APPLIES,
            Op::CallSpreadAmid => u32::from(w.a()) | Helpers::AMID,
            _ => u32::from(w.a()),
        };
        let (ask, next) = (self.cold(), self.block());
        self.open();
        let helper = self.helper(Helpers::SPREAD);
        let given = [u32::from(w.b()), count].map(|n| self.b.ins().iconst(I32, i64::from(n)));
        let call = self.b.ins().call_indirect(self.leave, helper, &[self.ctx, given[0], given[1]]);
        let argc = self.b.inst_results(call)[0];
        let argc = self.b.ins().ireduce(I32, argc);
        let not = self.b.ins().iconst(I32, i64::from(Helpers::NOT_SPREAD.cast_signed()));
        let is = self.b.ins().icmp(IntCC::NotEqual, argc, not);
        self.close();
        self.need(is, ask);
        let which = if matches!(op, Op::ConstructSpread | Op::ConstructArguments | Op::ConstructForward) { MachineCtx::CONSTRUCT } else { MachineCtx::CALL };
        self.call_given(which, w.b(), argc, w.b(), w.d());
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(ask);
        self.find_window();
        self.step(op);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        self.find_window();
        let first = self.first();
        self.forget_from(first + usize::from(w.b()), first + usize::from(w.d()));
    }

    /// The type of the value in register `x`, as `typeof` has it.
    fn type_of(&mut self, d: usize, x: usize) {
        const FUNCTION: i64 = 6;
        const OBJECT: i64 = 7;
        /// The names' numbers by kind, four bits each.
        const NUMBERS: u64 = {
            let (names, mut all, mut i) = ([(ValueTag::NULL, 7), (ValueTag::BOOL, 1), (ValueTag::STRING, 3), (ValueTag::SYMBOL, 4), (ValueTag::BIGINT, 5)], 0, 0);
            while i < names.len() {
                all |= names[i].1 << (4 * names[i].0);
                i += 1;
            }
            all
        };
        let word = self.word(x);
        let done = self.block();
        let which = self.b.append_block_param(done, I64);
        let (boxed, object, other) = (self.block(), self.block(), self.block());
        let number = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, ValueBits::BOXED_MIN.cast_signed());
        let two = self.b.ins().iconst(I64, 2);
        self.b.ins().brif(number, done, &[BlockArg::Value(two)], boxed, &[]);
        self.b.switch_to_block(boxed);
        let is = self.is_tag(word, ValueTag::OBJECT);
        self.b.ins().brif(is, object, &[], other, &[]);
        self.b.switch_to_block(object);
        let address = self.b.ins().bxor_imm_s(word, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let class = self.load(I8, address, Layout::OBJECT_CLASS);
        let callable = self.b.ins().band_imm_s(class, i64::from(Layout::OBJECT_CALLABLE_BIT));
        let [function, object] = [FUNCTION, OBJECT].map(|n| self.b.ins().iconst(I64, n));
        let one = self.b.ins().select(callable, function, object);
        self.b.ins().jump(done, &[BlockArg::Value(one)]);
        self.b.switch_to_block(other);
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        let kind = self.b.ins().iadd_imm_s(kind, -tag(0).cast_signed());
        let shift = self.b.ins().ishl_imm_u(kind, 2);
        let numbers = self.bits(NUMBERS);
        let one = self.b.ins().ushr(numbers, shift);
        let one = self.b.ins().band_imm_s(one, 15);
        self.b.ins().jump(done, &[BlockArg::Value(one)]);
        self.b.switch_to_block(done);
        let types = self.of_context(I64, MachineCtx::TYPES);
        let at = self.b.ins().ishl_imm_u(which, 3);
        let at = self.b.ins().iadd(types, at);
        let name = self.load(I64, at, 0);
        let word = self.b.ins().iadd_imm_s(name, (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed());
        self.put(d, word, Known { word: Some(word), tag: Some(tag(ValueTag::STRING)), ..Known::default() });
    }

    /// Whether the name of the property that the instruction is for is no element of a typed array, and none that only those have.
    fn fits_typed(&self) -> bool {
        let w = self.source.code.insns[self.pc];
        let name = usize::from(if w.op() == Some(Op::CallNamed) { w.d() } else { w.b() });
        matches!(w.op(), Some(Op::CallNamed | Op::GetNamed)) && matches!(self.source.code.constants.get(name), Some(Constant::String(s)) if Source::is_common(s))
    }

    fn is_length(source: &Source, name: usize) -> bool {
        matches!(source.code.constants.get(name), Some(Constant::String(s)) if &**s == "length")
    }

    /// Whether the call `w` is likely to be one of `String.prototype.charCodeAt`.
    fn is_char_code(source: &Source, pc: usize, w: Insn) -> bool {
        w.a() > 0 && Self::method(source, pc, w) == Some("charCodeAt")
    }

    /// The name of the method that the call `w` at `pc` is likely to be of. If its arguments take more than a few moves, the method was read before them.
    fn method<'s>(source: &'s Source, pc: usize, w: Insn) -> Option<&'s str> {
        let name = match w.op()? {
            Op::CallNamed => w.d(),
            Op::Call => Self::callee(source, pc, w).filter(|&(op, _)| op == Op::GetNamed)?.1,
            _ => return None,
        };
        Self::text_of(source, name)
    }

    /// The instruction before that most likely gives what the [`Op::Call`] `w` calls, and the constant with the name that it had there.
    fn callee(source: &Source, pc: usize, w: Insn) -> Option<(Op, u16)> {
        /// How many instructions to look back at.
        const FAR: usize = 80;
        let win = usize::from(w.b());
        let writes = |w: &&Insn| w.op().is_none_or(|op| Writes::of(op, **w).to(win));
        let from = source.code.insns[..pc].iter().rev().take(FAR).find(writes)?;
        match from.op()? {
            op @ Op::GetNamed => Some((op, from.b())),
            op @ Op::LoadGlobal => Some((op, u16::try_from(from.imm32()).ok()?)),
            _ => None,
        }
    }

    fn text_of(source: &Source, constant: u16) -> Option<&str> {
        match source.code.constants.get(usize::from(constant)) {
            Some(Constant::String(s)) => Some(s),
            _ => None,
        }
    }

    /// What the call `w` is likely to do, if that is a function of `Math` that can be done here.
    fn of_math(source: &Source, pc: usize, w: Insn) -> Option<Reads> {
        // Other things than `Math` have methods with the names of those that take a call too.
        let named = Self::method(source, pc, w).and_then(Reads::of_math).filter(|what| what.work().is_none());
        named.or_else(|| source.native(pc).map(|likely| likely.reads)).filter(|what| what.takes(w.a()))
    }

    /// Goes on if `callee` is a function that does what `want` says, else to `other`.
    fn is_native(&mut self, callee: Value, want: Reads, other: Block) {
        let function = self.b.ins().bxor_imm_s(callee, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(function);
        self.need(is, other);
        let call = self.reference(function, Layout::OBJECT_CALL, other);
        for (offset, want) in [(0, Layout::FAST_NATIVE_TAG), (Layout::FAST_NATIVE_READS, want as u8)] {
            let byte = self.load(I8, call, offset);
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, byte, i64::from(want));
            self.need(is, other);
        }
    }

    /// Calls a method that is likely to be the function of `Math` that `what` says, on numbers. It is not an entry that comes next, so what is
    /// known of the registers before the window stays known.
    fn math(&mut self, w: Insn, what: Reads) -> Option<()> {
        let win = self.first() + usize::from(w.b());
        let (ask, other, done) = (self.cold(), self.cold(), self.block());
        // Read before the common case parts from the others, so that it is there after both.
        let whole = matches!(what, Reads::Imul | Reads::Clz32);
        let mut args: Vec<Value> = (0..usize::from(w.a())).map(|i| self.float(win + 2 + i)).collect();
        let sure: Vec<bool> = (0..args.len()).map(|i| self.known(win + 2 + i).int.is_some()).collect();
        let named = w.op() == Some(Op::CallNamed);
        let ret = if named { win } else { self.first() + usize::from(w.d()) };
        let word = if named { self.find(win + 1, ask) } else { self.word(win) };
        let out = self.b.append_block_param(done, F64);
        if named {
            self.store(word, self.window, win * 8);
        }
        self.is_native(word, what, other);
        for (i, (x, sure)) in args.iter_mut().zip(sure).enumerate() {
            if whole {
                *x = self.low(win + 2 + i, other).0;
            } else if !sure {
                let is = self.ordered(*x);
                self.need(is, other);
            }
        }
        let (&x, &y) = (args.first()?, args.last()?);
        let work = what.work().map(|which| self.helper(Helpers::WORKS + which * size_of::<usize>()));
        let ins = self.b.ins();
        let made = match what {
            _ if let Some(work) = work => {
                let none = ins.f64const(f64::NAN);
                let given = [0, 1, 2].map(|i| args.get(i).copied().unwrap_or(none));
                let call = self.b.ins().call_indirect(self.work, work, &given);
                self.reads(call);
                self.b.inst_results(call)[0]
            }
            Reads::Abs => ins.fabs(x),
            Reads::Floor => ins.floor(x),
            Reads::Ceil => ins.ceil(x),
            Reads::Trunc => ins.trunc(x),
            Reads::Round => {
                // Halves go up; what rounds to zero from below stays negative.
                let floor = ins.floor(x);
                let rest = self.b.ins().fsub(x, floor);
                let (half, one) = (self.b.ins().f64const(0.5), self.b.ins().f64const(1.0));
                let up = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, rest, half);
                let above = self.b.ins().fadd(floor, one);
                let above = self.b.ins().fcopysign(above, x);
                self.b.ins().select(up, above, floor)
            }
            Reads::Sqrt => ins.sqrt(x),
            Reads::Fround => {
                let single = ins.fdemote(F32, x);
                self.b.ins().fpromote(F64, single)
            }
            Reads::Min => args[1..].iter().fold(x, |least, &next| self.b.ins().fmin(least, next)),
            Reads::Max => args[1..].iter().fold(x, |most, &next| self.b.ins().fmax(most, next)),
            Reads::Clz32 => {
                let zeros = ins.clz(x);
                self.b.ins().fcvt_from_uint(F64, zeros)
            }
            _ => {
                let product = ins.imul(x, y);
                self.b.ins().fcvt_from_sint(F64, product)
            }
        };
        if what == Reads::Sqrt {
            // Of a negative number there is none, and what the processor gives then is not the one NaN that values have.
            let is = self.ordered(made);
            self.need(is, other);
        }
        self.store(made, self.window, ret * 8);
        self.b.ins().jump(done, &[BlockArg::Value(made)]);

        let before = self.state();
        self.b.switch_to_block(other);
        if self.inner.is_some() && !self.frames {
            self.b.ins().jump(ask, &[]);
        } else {
            self.call_window(MachineCtx::CALL, w.b(), w.a(), if named { w.b() } else { w.d() });
            self.find_window();
            self.number_or_leave(ret, done);
        }
        self.b.switch_to_block(ask);
        self.find_window();
        if self.back_after(w.op()?) {
            self.find_window();
            self.number_or_leave(ret, done);
        }
        self.b.switch_to_block(done);
        self.find_window();
        self.restore(before);
        self.moved();
        self.known.retain(|&r, _| r < win);
        self.known.insert(ret, Known { float: Some(out), number: true, ..Known::default() });
        Some(())
    }

    /// Goes to `done` with what is in register `r` if that is a number. Else the interpreter goes on after the instruction at hand.
    fn number_or_leave(&mut self, r: usize, done: Block) {
        let made = self.load(F64, self.window, r * 8);
        let word = self.b.ins().bitcast(I64, MemFlagsData::new(), made);
        let number = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, ValueBits::BOXED_MIN.cast_signed());
        if self.inner.is_some() {
            let after = self.after();
            self.b.ins().brif(number, done, &[BlockArg::Value(made)], after, &[]);
            return;
        }
        // A call that machine code made by itself does not say in the frame where that goes on.
        let pc = self.b.ins().iconst(I32, i64::try_from(self.pc + 1).unwrap_or(0));
        self.b.ins().brif(number, done, &[BlockArg::Value(made)], self.stray, &[BlockArg::Value(pc)]);
    }

    /// Calls `callee` if it is that function, the window has a string and one of its units is asked for, and all of them are ASCII; goes to
    /// `other` if not.
    fn char_code(&mut self, w: Insn, callee: Value, ret: usize, other: Block) -> Option<()> {
        let win = self.first() + usize::from(w.b());
        self.is_native(callee, Reads::CharCodeAt, other);
        let (string, is) = self.address(win + 1, ValueTag::STRING);
        if let Some(is) = is {
            self.need(is, other);
        }
        let code = self.unit(string, win + 2, other)?;
        let float = self.b.ins().fcvt_from_uint(F64, code);
        self.store(float, self.window, ret * 8);
        self.goto(self.pc + 1)
    }

    /// Whether the call `w` is likely to be one of a native that may need no call, see [`Native::quick`].
    fn takes_quick(&self, w: Insn) -> bool {
        (self.inner.is_none() || self.frames) && !self.merged.contains_key(&(self.which, self.pc)) && {
            let name = match w.op() {
                Some(Op::CallGlobal) => Self::text_of(self.source, w.d()),
                Some(Op::Call) => Self::callee(self.source, self.pc, w).and_then(|(_, name)| Self::text_of(self.source, name)),
                _ => Self::method(self.source, self.pc, w),
            };
            name.is_some_and(|name| Native::QUICK.binary_search(&name).is_ok()) || self.source.native(self.pc).is_some_and(|likely| likely.quick)
        }
    }

    /// Which method of a map or set the call `w` was always of, if that only looks something up.
    fn only_asks(&self, w: Insn) -> Option<Asks> {
        self.source.asks(self.pc).filter(|&asks| w.a() >= asks.least() && (asks != Asks::Push || w.a() == 1 && Layout::PLAIN_WRITES) && !self.is_cold() && self.source.trusts(self.pc) && !self.merged.contains_key(&(self.which, self.pc)))
    }

    /// Does what the call `w` is for if `callee` is that method and the answer is there. Else control goes on at `other`. Nothing changes by it.
    fn ask_map(&mut self, w: Insn, asks: Asks, callee: Value, ret: usize, other: Block) -> Option<()> {
        let win = self.first() + usize::from(w.b());
        if let Some(known) = self.source.shapes(self.pc).filter(|shapes| shapes.quick > 0 && shapes.asks == Some(asks)).map(|shapes| shapes.quick) {
            let known = self.reach(known);
            let same = self.b.ins().icmp(IntCC::Equal, callee, known);
            self.need(same, other);
        } else {
            let asked = (callee, Layout::FAST_NATIVE_ASKS, asks as u8);
            let forwards = (callee, Layout::FAST_NATIVE_FORWARD, Forward::Call as u8);
            let wants = if asks == Asks::HasOwnCalled { vec![forwards, (self.word(win + 1), Layout::FAST_NATIVE_ASKS, Asks::HasOwn as u8)] } else { vec![asked] };
            for (function, offset, want) in wants {
                let function = self.b.ins().bxor_imm_s(function, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
                let is = self.is_address(function);
                self.need(is, other);
                let call = self.reference(function, Layout::OBJECT_CALL, other);
                for (offset, want) in [(0, Layout::FAST_NATIVE_TAG), (offset, want)] {
                    let byte = self.load(I8, call, offset);
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, byte, i64::from(want));
                    self.need(is, other);
                }
            }
        }
        let at = win + usize::from(asks.least());
        let (this, key) = (self.word(at), self.word(at + 1));
        match asks {
            Asks::HasOwn | Asks::HasOwnOf | Asks::HasOwnCalled => {
                if self.named {
                    let usual = self.cold();
                    self.place_named(this, key, usual)?;
                    let word = self.bits(ValueBits::TRUE);
                    self.store(word, self.window, ret * 8);
                    self.goto(self.pc + 1)?;
                    self.b.switch_to_block(usual);
                }
                let slowly = self.cold();
                // Not the key itself: numbers can have the bits of tags that are for something else.
                let tag = self.tag_of(at + 1, slowly);
                let (object, place) = self.known_place(this, tag, Layout::OBJECT_ORDINARY_BIT, slowly);
                // Elsewhere is above it, or nowhere: then the entry is for the prototype that is known with it.
                let (above, known) = (self.more(), self.more());
                let owns = self.b.append_block_param(known, I8);
                let cell = self.load(I64, place, Places::CELL);
                let is_own = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, cell, 0);
                self.b.ins().brif(is_own, known, &[BlockArg::Value(is_own)], above, &[]);
                self.b.switch_to_block(above);
                let proto = self.load(I64, object, Layout::OBJECT_PROTO);
                let (proto, want) = (self.pointer(proto), self.load(I64, place, Places::WITH));
                let same = self.b.ins().icmp(IntCC::Equal, proto, want);
                self.need(same, slowly);
                self.b.ins().jump(known, &[BlockArg::Value(is_own)]);
                self.b.switch_to_block(known);
                let wide = self.b.ins().uextend(I64, owns);
                let word = self.b.ins().iadd_imm_s(wide, ValueBits::FALSE.cast_signed());
                self.store(word, self.window, ret * 8);
                self.goto(self.pc + 1)?;
                self.b.switch_to_block(slowly);
                let helper = self.helper(Helpers::OWNS);
                let word = self.native(self.answer, helper, this, Some(key));
                let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                self.need(made, other);
                self.store(word, self.window, ret * 8);
                return self.goto(self.pc + 1);
            }
            // Also with a third argument, for whom a getter would be called: this gives values only, a getter goes to the native. Whoever changes that has to
            // let only calls with two arguments through.
            Asks::Get => {
                let slowly = self.cold();
                let tag = self.tag_of(at + 1, slowly);
                let place = self.place_of(this, tag, Layout::OBJECT_ORDINARY_BIT, true, slowly);
                let word = self.load(I64, place, 0);
                self.data(word, slowly);
                self.store(word, self.window, ret * 8);
                self.goto(self.pc + 1)?;
                self.b.switch_to_block(slowly);
                let helper = self.helper(Helpers::KEYED);
                let word = self.native(self.answer, helper, this, Some(key));
                self.forget_views();
                let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                self.need(made, other);
                self.store(word, self.window, ret * 8);
                return self.goto(self.pc + 1);
            }
            Asks::WeakGet | Asks::WeakMapHas | Asks::WeakSetHas => {
                let slowly = self.cold();
                let value = self.weak_value(this, key, if asks == Asks::WeakSetHas { Layout::KIND_SET } else { Layout::KIND_MAP }, slowly);
                let word = if asks == Asks::WeakGet { value } else { self.bits(ValueBits::TRUE) };
                self.store(word, self.window, ret * 8);
                self.goto(self.pc + 1)?;
                self.b.switch_to_block(slowly);
            }
            Asks::IsArray => {
                let (slowly, another, not, done) = (self.cold(), self.block(), self.block(), self.block());
                let out = self.b.append_block_param(done, I64);
                let (object, is) = self.address(win + 2, ValueTag::OBJECT);
                if let Some(is) = is {
                    self.need(is, not);
                }
                self.class(object, Layout::OBJECT_ARRAY_BIT, another);
                let word = self.bits(ValueBits::TRUE);
                self.b.ins().jump(done, &[BlockArg::Value(word)]);
                // Objects of other kinds may stand for an array.
                self.b.switch_to_block(another);
                self.class(object, Layout::OBJECT_PLAIN_BIT, slowly);
                self.b.ins().jump(not, &[]);
                self.b.switch_to_block(not);
                let word = self.bits(ValueBits::FALSE);
                self.b.ins().jump(done, &[BlockArg::Value(word)]);
                self.b.switch_to_block(done);
                self.store(out, self.window, ret * 8);
                self.goto(self.pc + 1)?;
                self.b.switch_to_block(slowly);
            }
            Asks::Push => {
                let places = Helpers::set_places(win + 2, win + 1)?;
                let (places, at) = (self.b.ins().iconst(I32, i64::from(places)), self.b.ins().iconst(I64, MachineCtx::AT_END));
                let count = self.append(places, at);
                let slowly = self.cold();
                self.need(count, slowly);
                let count = self.b.ins().fcvt_from_uint(F64, count);
                self.store(count, self.window, ret * 8);
                self.goto(self.pc + 1)?;
                self.b.switch_to_block(slowly);
                return self.quick(w, callee, ret, other);
            }
            Asks::Nothing | Asks::MapGet | Asks::MapHas | Asks::SetHas | Asks::SetAdd => {}
        }
        let helper = self.helper(Helpers::ANSWERS + asks as usize * size_of::<usize>());
        let word = self.native(self.answer, helper, this, Some(key));
        let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(made, other);
        self.store(word, self.window, ret * 8);
        self.goto(self.pc + 1)
    }

    /// What the weak map `this` has for `key`, or something else than the empty word for a weak set, if that is found with a look at two places. Goes to
    /// `other` if it is not, whatever the reason.
    fn weak_value(&mut self, this: Value, key: Value, kind: u32, other: Block) -> Value {
        let object = self.b.ins().bxor_imm_s(this, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(object);
        self.need(is, other);
        let state = self.reference(object, Layout::OBJECT_STATE, other);
        let is = self.load(I32, state, Layout::STATE_KIND);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, is, i64::from(kind));
        self.need(is, other);
        let entries = self.load(I64, state, Layout::STATE_ENTRIES);
        let done = self.more();
        let out = self.b.append_block_param(done, I64);
        // The places without a key have bits that no object has.
        let kept = self.key_of_weak(key, other);
        let last = self.load(I64, entries, Layout::WEAK_LAST);
        let same = self.b.ins().icmp(IntCC::Equal, last, kept);
        let (at_last, search) = (self.more(), self.more());
        self.b.ins().brif(same, at_last, &[], search, &[]);
        self.b.switch_to_block(at_last);
        let value = self.load(I64, entries, Layout::WEAK_LAST + 8);
        self.b.ins().jump(done, &[BlockArg::Value(value)]);
        self.b.switch_to_block(search);
        let (front, mask) = (self.load(I64, entries, Layout::WEAK_FRONT), self.load(I64, entries, Layout::WEAK_MASK));
        let mixed = self.b.ins().imul_imm_s(kept, Layout::WEAK_FACTOR.cast_signed());
        let first = self.b.ins().ushr_imm_u(mixed, i64::from(Layout::WEAK_SHIFT));
        let mut at = first;
        for step in 0..2 {
            let i = self.b.ins().band(at, mask);
            let i = self.b.ins().ishl_imm_u(i, i64::from(Layout::WEAK_ENTRY.trailing_zeros()));
            let entry = self.b.ins().iadd(front, i);
            let is = self.load(I64, entry, 0);
            let same = self.b.ins().icmp(IntCC::Equal, is, kept);
            let (found, next) = (self.more(), if step == 0 { self.more() } else { other });
            self.b.ins().brif(same, found, &[], next, &[]);
            self.b.switch_to_block(found);
            let value = self.load(I64, entry, Layout::WEAK_VALUE);
            self.b.ins().jump(done, &[BlockArg::Value(value)]);
            if step == 0 {
                self.b.switch_to_block(next);
                at = self.b.ins().iadd_imm_s(first, 1);
            }
        }
        self.b.switch_to_block(done);
        out
    }

    /// `key`, if it is an object: with anything else control goes on at `other`.
    fn key_of_weak(&mut self, key: Value, other: Block) -> Value {
        let is = self.b.ins().ushr_imm_u(key, i64::from(ValueBits::TAG_SHIFT));
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, is, tag(ValueTag::OBJECT).cast_signed());
        self.need(is, other);
        key
    }

    /// Does what the call `w` is for, without the call, if `callee` is a native that can. Else control goes on at `other`.
    fn quick(&mut self, w: Insn, callee: Value, ret: usize, other: Block) -> Option<()> {
        let win = self.first() + usize::from(w.b());
        let quick = self.source.shapes(self.pc).map_or(0, |shapes| shapes.quick);
        if quick > 0 {
            let known = self.reach(quick);
            let same = self.b.ins().icmp(IntCC::Equal, callee, known);
            self.need(same, other);
        } else {
            self.has_quick(callee, other)?;
        }
        let helper = self.helper(Helpers::QUICK);
        let argc = self.b.ins().iconst(I32, i64::from(w.a()));
        let window = self.b.ins().iadd_imm_s(self.window, i64::try_from(win * 8).ok()?);
        let word = self.native(self.find, helper, argc, Some(window));
        let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
        self.need(made, other);
        self.store(word, self.window, ret * 8);
        // It may have been one that adds to a list.
        self.seen.values_mut().for_each(|seen| (seen.list, seen.open, seen.store) = (None, false, None));
        self.goto(self.pc + 1)
    }

    /// Goes to `other` unless `callee` is a native function with a quick way.
    fn has_quick(&mut self, callee: Value, other: Block) -> Option<()> {
        let function = self.b.ins().bxor_imm_s(callee, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let is = self.is_address(function);
        self.need(is, other);
        let call = self.reference(function, Layout::OBJECT_CALL, other);
        let kind = self.load(I8, call, 0);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_NATIVE_TAG));
        self.need(is, other);
        self.reference(call, Layout::FAST_NATIVE_QUICK, other);
        Some(())
    }

    /// The unit of the string at `string` that register `r` says; goes to `other` if there is none.
    fn unit(&mut self, string: Value, r: usize, other: Block) -> Option<Value> {
        let (at, whole) = self.index(r);
        if let Some(whole) = whole {
            self.need(whole, other);
        }
        let trusted = MemFlagsData::trusted();
        let (length, units) = (self.load(I32, string, Layout::STR_LEN), self.load(I32, string, Layout::STR_UNITS));
        let within = self.b.ins().uextend(I64, units);
        let within = self.b.ins().icmp(IntCC::UnsignedLessThan, at, within);
        self.need(within, other);
        let (part, found, wide, made) = (self.block(), self.block(), self.cold(), self.block());
        let (holder, start) = (self.b.append_block_param(found, I64), self.b.append_block_param(found, I64));
        let out = self.b.append_block_param(made, I32);
        let simple = self.b.ins().icmp(IntCC::Equal, length, units);
        let zero = self.b.ins().iconst(I64, 0);
        self.need(simple, wide);
        let whole = self.load(I64, string, Layout::STR_WHOLE);
        self.b.ins().brif(whole, part, &[], found, &[BlockArg::Value(string), BlockArg::Value(zero)]);
        self.b.switch_to_block(part);
        let whole = self.reference(string, Layout::STR_WHOLE, other);
        let from = self.load(I32, string, Layout::STR_START);
        let from = self.b.ins().uextend(I64, from);
        self.b.ins().jump(found, &[BlockArg::Value(whole), BlockArg::Value(from)]);
        self.b.switch_to_block(found);
        let place = self.b.ins().iadd(holder, start);
        let place = self.b.ins().iadd(place, at);
        let unit = self.b.ins().uload8(I32, trusted, place, i32::try_from(Layout::STR_BYTES).ok()?);
        self.b.ins().jump(made, &[BlockArg::Value(unit)]);
        // Not all of it is ASCII: the units are after the bytes.
        self.b.switch_to_block(wide);
        let (part, found) = (self.cold(), self.cold());
        let (holder, before) = (self.b.append_block_param(found, I64), self.b.append_block_param(found, I64));
        let whole = self.load(I64, string, Layout::STR_WHOLE);
        self.b.ins().brif(whole, part, &[], found, &[BlockArg::Value(string), BlockArg::Value(zero)]);
        self.b.switch_to_block(part);
        let whole = self.reference(string, Layout::STR_WHOLE, other);
        let from = self.load(I32, string, Layout::STR_UNITS_BEFORE);
        let from = self.b.ins().uextend(I64, from);
        self.b.ins().jump(found, &[BlockArg::Value(whole), BlockArg::Value(from)]);
        self.b.switch_to_block(found);
        let room = self.load(I32, holder, Layout::STR_CAPACITY);
        let room = self.b.ins().band_imm_u(room, i64::from(Layout::STR_ROOM));
        let room = self.b.ins().uextend(I64, room);
        let room = self.b.ins().iadd_imm_s(room, 1);
        let room = self.b.ins().band_imm_s(room, -2);
        let place = self.b.ins().iadd(holder, room);
        let at = self.b.ins().iadd(at, before);
        let at = self.b.ins().ishl_imm_u(at, 1);
        let place = self.b.ins().iadd(place, at);
        let unit = self.b.ins().uload16(I32, trusted, place, i32::try_from(Layout::STR_BYTES).ok()?);
        self.b.ins().jump(made, &[BlockArg::Value(unit)]);
        self.b.switch_to_block(made);
        Some(out)
    }

    /// Character `y` of the string in register `x`, as a string.
    fn character(&mut self, x: usize, y: usize, other: Block) -> Option<Value> {
        let (string, is) = self.address(x, ValueTag::STRING);
        if let Some(is) = is {
            self.need(is, other);
        }
        let code = self.unit(string, y, other)?;
        // There are strings for those.
        let ascii = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, code, 128);
        self.need(ascii, other);
        let chars = self.of_context(I64, MachineCtx::CHARS);
        let code = self.b.ins().uextend(I64, code);
        let at = self.b.ins().ishl_imm_u(code, 3);
        let at = self.b.ins().iadd(chars, at);
        let one = self.load(I64, at, 0);
        Some(self.b.ins().iadd_imm_s(one, (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed()))
    }

    fn get_named(&mut self, d: usize, x: usize, name: usize) {
        if Self::is_length(self.source, name) {
            return self.length(d, x);
        }
        let ask = self.cold();
        let word = self.find(x, ask);
        let sure = self.is_plain_after().then_some((x, ValueTag::OBJECT));
        self.word_or_ask(Op::GetNamed, Some((d, word, None)), sure, ask);
    }

    fn set_named(&mut self, op: Op, d: usize, x: usize) {
        let ask = self.cold();
        // Read before the common case parts from the others, so that they are there after both.
        let word = self.word(d);
        self.word(x);
        // What a definition found with a shape is like what it makes, as in a literal whose properties are all there from the start.
        if Layout::PLAIN_WRITES
            && matches!(self.source.hint(self.pc), Hint::Found { above: 0, .. })
            && self.source.shapes(self.pc).is_some_and(|shapes| shapes.data)
            && let Some(at) = self.property(x, ask)
        {
            self.store(word, at, 0);
            self.forget_globals();
            return self.word_or_ask(op, None, None, ask);
        }
        if Layout::PLAIN_WRITES
            && op != Op::DefineNamed
            && self.tag_here().is_some()
            && let Some(marked) = self.source.marks(self.pc)
            && let Some(object) = self.marked(x, marked, ask)
        {
            let done = self.block();
            self.at_marks(object, self.seen(x).marks, marked, ask, |s, at| {
                s.store(word, at, 0);
                s.b.ins().jump(done, &[]);
            });
            self.b.switch_to_block(done);
            self.forget_globals();
            return self.word_or_ask(op, None, None, ask);
        }
        if Layout::PLAIN_WRITES
            && !(matches!(self.source.hint(self.pc), Hint::Adds { .. }) && self.source.shapes(self.pc).is_some())
            && let Some(tag) = self.tag_here()
        {
            let assign = op != Op::DefineNamed;
            let (first, other, done) = (self.block(), self.cold(), self.block());
            let before = self.state();
            self.b.ins().jump(first, &[]);
            self.b.switch_to_block(other);
            self.set_known(x, tag, Layout::OBJECT_PLAIN_BIT, assign, word, done, ask);
            self.b.switch_to_block(first);
            if let Some(marked) = self.source.marks(self.pc).filter(|_| assign) {
                let rest = if marked.whole { other } else { self.block() };
                let (object, is) = self.address(x, ValueTag::OBJECT);
                if let Some(is) = is {
                    self.need(is, other);
                }
                self.at_marks(object, None, marked, rest, |s, at| {
                    s.store(word, at, 0);
                    s.b.ins().jump(done, &[]);
                });
                let rest = if marked.whole { self.cold() } else { rest };
                self.b.switch_to_block(rest);
            }
            let written = match self.source.hint(self.pc) {
                // Control never comes here.
                _ if self.source.marks(self.pc).is_some_and(|marked| assign && marked.whole) => None,
                Hint::Adds { depth, slot, bare, over } => self.add_property(x, word, (depth, slot, bare, over), assign, other),
                Hint::Found { above: 1.., .. } => None,
                Hint::Found { .. } => self.write_named(x, word, other),
                _ if assign => self.write_named(x, word, other),
                _ => None,
            };
            self.b.ins().jump(if written.is_some() { done } else { other }, &[]);
            self.b.switch_to_block(done);
            // Both ways come here, and only the first one learned what shape the object has.
            self.restore(before);
            // It may have got the property, and others may be the same object.
            self.seen.values_mut().for_each(|seen| (seen.shape, seen.store, seen.marks) = (None, None, None));
            self.forget_globals();
            let sure = self.is_plain_after().then_some((x, ValueTag::OBJECT));
            return self.word_or_ask(op, None, sure, ask);
        }
        if let Hint::Adds { depth, slot, bare, over } = self.source.hint(self.pc)
            && Layout::PLAIN_WRITES
            && self.add_property(x, word, (depth, slot, bare, over), op != Op::DefineNamed, ask).is_some()
        {
            let sure = Some((x, ValueTag::OBJECT));
            return self.word_or_ask(op, None, sure, ask);
        }
        let own = !matches!(self.source.hint(self.pc), Hint::Found { above: 1.., .. });
        let before = self.state();
        let place = if own && Layout::PLAIN_WRITES { self.property(x, ask) } else { None };
        let Some(at) = place else {
            self.b.ins().jump(ask, &[]);
            self.b.switch_to_block(ask);
            self.restore(before);
            return self.hand_over_quietly(op);
        };
        self.write(word, at, ask);
        self.forget_globals();
        let sure = self.is_plain_after().then_some((x, ValueTag::OBJECT));
        self.word_or_ask(op, None, sure, ask);
    }

    /// Writes `word` to the object's own property that [`Self::property`] is about.
    fn write_named(&mut self, x: usize, word: Value, other: Block) -> Option<()> {
        let at = self.property(x, other)?;
        self.write(word, at, other);
        Some(())
    }

    /// Writes `word` to the property at `at`, unless that is an accessor.
    fn write(&mut self, word: Value, at: Value, other: Block) {
        let old = self.load(I64, at, 0);
        let kind = self.b.ins().ushr_imm_u(old, i64::from(ValueBits::TAG_SHIFT));
        let data = self.b.ins().icmp_imm_s(IntCC::NotEqual, kind, tag(ValueTag::ACCESSOR).cast_signed());
        self.need(data, other);
        self.store(word, at, 0);
    }

    /// Gives the object in register `x` the property that the instruction added the last time, with the value `word`; goes to `ask` if that takes more.
    /// None, and nothing is done, if it always does.
    fn add_property(&mut self, x: usize, word: Value, (depth, slot, bare, over): (u8, u32, bool, bool), assign: bool, ask: Block) -> Option<()> {
        let index = slot as usize;
        if depth > ABOVE || index >= Layout::INLINE_PROPS + Layout::PROPERTY_CELLS {
            return None;
        }
        let at = self.source.cache(self.pc)? as usize * CacheLayout::PROPERTY;
        if let Some(shapes) = self.source.shapes(self.pc) {
            let object = self.receiver(x, shapes, ask);
            self.is_open(object, ask);
            if assign {
                let last = self.above(object, &shapes.chain, ask);
                if !over {
                    self.is_last(last, ask);
                }
            }
            let place = self.new_place(object, index, ask)?;
            self.store(word, place, 0);
            let to = self.bits(shapes.to as u64);
            self.store(to, object, Layout::OBJECT_SHAPE);
            // Others of that shape may be the same object.
            for seen in self.seen.values_mut().filter(|seen| seen.shape == Some(shapes.own)) {
                seen.shape = None;
            }
            self.seen.values_mut().for_each(|seen| (seen.store, seen.marks) = (None, None));
            let it = self.word(x);
            self.learn(it, shapes, shapes.to);
            self.forget_globals();
            return Some(());
        }
        let (object, is) = self.address(x, ValueTag::OBJECT);
        if let Some(is) = is {
            self.need(is, ask);
        }
        let caches = self.caches();
        let place = self.load(I64, caches, at + CacheLayout::PROPERTY_SLOT);
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, place, CacheLayout::place_of_new(slot, depth, over).cast_signed());
        self.need(same, ask);
        let shape = self.load(I64, object, Layout::OBJECT_SHAPE);
        let want = self.load(I64, caches, at + CacheLayout::PROPERTY_SHAPE);
        if bare {
            let still = self.b.ins().icmp_imm_s(IntCC::Equal, want, CacheLayout::BARE);
            self.need(still, ask);
            let none = self.b.ins().icmp_imm_s(IntCC::Equal, shape, 0);
            self.need(none, ask);
            self.no_dict(object, ask);
        } else {
            let same = self.b.ins().icmp(IntCC::Equal, shape, want);
            self.need(same, ask);
        }
        self.class(object, Layout::OBJECT_PLAIN_BIT, ask);
        self.is_open(object, ask);
        let far = self.load(I64, caches, at + CacheLayout::PROPERTY_FAR);
        if bare {
            // Only then it gets the shape that the other one got.
            let proto = self.reference(object, Layout::OBJECT_PROTO, ask);
            let state = self.reference(proto, Layout::OBJECT_STATE, ask);
            let (root, want) = (self.load(I64, state, Layout::STATE_ROOT), self.load(I64, far, CacheLayout::FAR_ROOT));
            let same = self.b.ins().icmp(IntCC::Equal, root, want);
            self.need(same, ask);
        }
        if assign {
            let last = self.holder(object, far, depth, ask);
            if !over {
                self.is_last(last, ask);
            }
        }
        let place = self.new_place(object, index, ask)?;
        let to = self.load(I64, far, CacheLayout::FAR_TO);
        self.store(word, place, 0);
        self.store(to, object, Layout::OBJECT_SHAPE);
        self.seen.values_mut().for_each(|seen| (seen.shape, seen.store, seen.marks) = (None, None, None));
        self.forget_globals();
        Some(())
    }

    /// Goes to `ask` if the object gets no more properties, or somebody wants to know if it does.
    fn is_open(&mut self, object: Value, ask: Block) {
        let flags = self.load(I8, object, Layout::OBJECT_FLAGS);
        let closed = self.b.ins().band_imm_u(flags, i64::from(Layout::OBJECT_CLOSED));
        let open = self.b.ins().icmp_imm_s(IntCC::Equal, closed, 0);
        self.need(open, ask);
    }

    /// Goes to `ask` if the object has a prototype.
    fn is_last(&mut self, object: Value, ask: Block) {
        let above = self.load(I64, object, Layout::OBJECT_PROTO);
        let above = self.b.ins().ishl_imm_u(above, 16);
        let none = self.b.ins().icmp_imm_s(IntCC::Equal, above, 0);
        self.need(none, ask);
    }

    /// Where the properties of the object are that are not in itself, in one piece with room for number `cell`; goes to `ask` if that cannot be.
    fn store_with_room(&mut self, object: Value, cell: Value, ask: Block) -> Value {
        let (look, full, made) = (self.more(), self.cold(), self.more());
        let out = self.b.append_block_param(made, I64);
        let store = self.load(I64, object, Layout::OBJECT_STORE);
        let store = self.pointer(store);
        self.b.ins().brif(store, look, &[], full, &[]);
        self.b.switch_to_block(look);
        let cells = self.load(I64, store, 0);
        let leaf = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThanOrEqual, cells, i64::try_from(Layout::PROPERTY_CELLS).expect("offsets are small"));
        self.need(leaf, ask);
        let room = self.b.ins().icmp(IntCC::UnsignedGreaterThan, cells, cell);
        self.b.ins().brif(room, made, &[BlockArg::Value(store)], full, &[]);
        self.b.switch_to_block(full);
        let helper = self.helper(Helpers::ROOM);
        let number = self.b.ins().ireduce(I32, cell);
        let word = self.b.ins().bor_imm_s(object, (tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
        let call = self.b.ins().call_indirect(self.next, helper, &[self.ctx, number, word, cell]);
        let store = self.b.inst_results(call)[0];
        self.need(store, ask);
        self.b.ins().jump(made, &[BlockArg::Value(store)]);
        self.b.switch_to_block(made);
        out
    }

    /// Where property `index`, which the object is to get, goes; goes to `ask` if there is no room yet.
    fn new_place(&mut self, object: Value, index: usize, ask: Block) -> Option<Value> {
        let place = match index.checked_sub(Layout::INLINE_PROPS) {
            None => self.b.ins().iadd_imm_s(object, i64::try_from(Layout::OBJECT_INLINE + index * Layout::CELL).ok()?),
            Some(cell) => {
                let cell_word = self.b.ins().iconst(I64, i64::try_from(cell).ok()?);
                let store = self.store_with_room(object, cell_word, ask);
                self.b.ins().iadd_imm_s(store, i64::try_from(Layout::STORE_CELLS + cell * Layout::CELL).ok()?)
            }
        };
        Some(place)
    }

    /// Whether the property instruction at hand goes by an object whose properties are where those of an ordinary one are.
    fn finds_plain(&self) -> bool {
        matches!(self.source.hint(self.pc), Hint::Found { above: 0..=ABOVE, .. })
    }

    /// Whether the object that the property instruction at hand is for is a plain one after it. Typed arrays are found by their shapes too.
    fn is_plain_after(&self) -> bool {
        if let Hint::Found { above: 1.., bare: true, .. } = self.source.hint(self.pc)
            && self.fits_typed()
        {
            return false;
        }
        self.finds_plain() && self.source.shapes(self.pc).is_none_or(|shapes| shapes.plain) && self.source.cases(self.pc).iter().all(|case| case.plain)
    }

    /// What a constructor returns that has `x` as the result and fills the object in register `this`.
    fn constructed(&mut self, x: usize, this: usize) -> (Value, Known) {
        let object = tag(ValueTag::OBJECT);
        let known = self.known(x);
        if known.tag == Some(object) {
            return (self.word(x), known);
        }
        let receiver = self.word(this);
        let made = Known { tag: Some(object), ..Known::default() };
        if known.tag.is_some() || known.number {
            return (receiver, made);
        }
        let word = self.word(x);
        let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, object.cast_signed());
        (self.b.ins().select(is, word, receiver), made)
    }

    /// Makes the object for the constructor that the instruction called before, and calls that or has its instructions here. None, and nothing is done, if
    /// that is not known.
    fn construct(&mut self, w: Insn) -> Option<()> {
        if !Layout::PLAIN_WRITES || self.inner.is_some() && !self.frames {
            return None;
        }
        let (at, form) = self.source.image(self.pc)?;
        // Sanderling: index the portable per-function `Direct` table by bytecode call-site rank so
        // `Script::construct` works in Pass-2 shelf-cached code without baking raw heap pointers.
        let site = u32::try_from(self.pc).ok().and_then(|pc| self.shape.directs.binary_search(&pc).ok())?;
        let call_offset = i64::try_from(site.checked_mul(Direct::SIZE)?).ok()?;
        let first = self.first();
        let (win, d) = (first + usize::from(w.b()), first + usize::from(w.d()));
        let (ask, next) = (self.cold(), self.block());
        let (class, target) = (self.word(win), self.word(win + 1));
        let images = self.images(at, form, ask);
        let at = at * size_of::<Image>();
        let its = self.load(I64, images, at + Image::CLASS);
        let same = self.b.ins().icmp(IntCC::Equal, its, class);
        self.need(same, ask);
        // The parent of a derived one makes the object.
        let above = form.kind == j8framework::ImageKind::Above;
        let before = self.state();
        let callee = form.through.then(|| {
            // It has no constructor of its own, and still has the parent whose that is.
            let place = self.load(I64, images, at + Image::PARENT_AT);
            let (now, then) = (self.load(I64, place, 0), self.load(I64, images, at + Image::PARENT));
            let same = self.b.ins().icmp(IntCC::Equal, now, then);
            self.need(same, ask);
            self.load(I64, images, at + Image::MAKER)
        });
        let known = Known { tag: Some(tag(ValueTag::OBJECT)), ..Known::default() };
        if above {
            if let Some(callee) = callee {
                self.put(win, callee, Known { word: Some(callee), ..known });
            }
        } else {
            if class != target {
                let its = self.load(I64, images, at + Image::TARGET);
                let same = self.b.ins().icmp(IntCC::Equal, its, target);
                self.need(same, ask);
            }
            let place = self.load(I64, images, at + Image::PROTOTYPE_AT);
            let (now, then) = (self.load(I64, place, 0), self.load(I64, images, at + Image::PROTOTYPE));
            let same = self.b.ins().icmp(IntCC::Equal, now, then);
            self.need(same, ask);
            let made = self.copy(images, at, form, None, ValueTag::OBJECT, ask)?;
            self.put(win + 1, made, Known { word: Some(made), ..known });
            if let Some(callee) = callee {
                self.put(win, callee, Known { word: Some(callee), ..known });
            }
            self.merge(win, usize::from(w.a()), d)?;
        }
        // For another function than the last one. No register is in use there, as those of the function called begin with the window.
        self.store(target, self.window, (win + 2 + usize::from(w.a())) * 8);
        self.open();
        let to = self.of_context(I64, MachineCtx::DIRECT);
        let data = self.inner.map_or(self.prepared, |inner| inner.data);
        let directs = self.load(I64, data, CallLayout::DIRECTS);
        let call = if call_offset == 0 { directs } else { self.b.ins().iadd_imm_s(directs, call_offset) };
        let call = self.b.ins().call_indirect(self.seeker, to, &[self.ctx, call]);
        // What it returned is only looked at here, as nothing else knows that it was to construct something.
        let word = self.b.inst_results(call)[1];
        self.returned(call, w.b(), w.d());
        self.find_window();
        if !above {
            let (another, done) = (self.block(), self.block());
            let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::OBJECT).cast_signed());
            self.b.ins().brif(is, done, &[], another, &[]);
            self.b.switch_to_block(another);
            let receiver = self.load(I64, self.window, (win + 1) * 8);
            self.store(receiver, self.window, d * 8);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
        }
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(ask);
        self.restore(before);
        self.find_window();
        self.call_window(MachineCtx::CONSTRUCT, w.b(), w.a(), w.d());
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        self.find_window();
        self.forget_from(win, d);
        self.known.insert(d, Known { tag: Some(tag(ValueTag::OBJECT)), ..Known::default() });
        Some(())
    }

    /// Makes what the instruction made before, with the tag `t`, in the context in register `x` if it takes one: puts a copy of that in the
    /// memory that comes next, or has the executor do it if there is none left. None, and nothing is done, if it always takes that.
    fn make(&mut self, op: Op, d: usize, x: usize, t: u8) -> Option<()> {
        if !Layout::PLAIN_WRITES || self.inner.is_some() && !self.frames {
            return None;
        }
        let (at, form) = self.source.image(self.pc)?;
        let at = at * size_of::<Image>();
        let ask = self.cold();
        let context = form.context().map(|to| (to, self.context(x, ask)));
        if form.is_outer() {
            let word = self.word(x);
            let address = self.b.ins().bxor_imm_s(word, (tag(ValueTag::CONTEXT) << ValueBits::TAG_SHIFT).cast_signed());
            let before = self.b.ins().iadd_imm_s(address, -1);
            let none = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, before, (1_i64 << ValueBits::TAG_SHIFT) - 1);
            self.need(none, ask);
        }
        let images = self.images(at / size_of::<Image>(), form, ask);
        let made = self.copy(images, at, form, context, t, ask)?;
        self.word_or_ask(op, Some((d, made, Some(t))), None, ask);
        Some(())
    }

    /// Where the images of the function at hand are, if the one at `at` is good and of the form; goes to `ask` if not.
    fn images(&mut self, at: usize, form: j8framework::Form, ask: Block) -> Value {
        let at = at * size_of::<Image>();
        let prepared = self.inner.map_or(self.prepared, |inner| inner.data);
        let images = self.load(I64, prepared, CallLayout::IMAGES);
        let (then, now) = (self.load(I64, images, at + Image::GENERATION), self.of_context(I64, MachineCtx::GENERATION));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, ask);
        let (then, now) = (self.load(I64, images, at + Image::REALM), self.of_context(I64, MachineCtx::TEXT));
        let same = self.b.ins().icmp(IntCC::Equal, then, now);
        self.need(same, ask);
        let is = self.load(I64, images, at + Image::FORM);
        let same = self.b.ins().icmp_imm_s(IntCC::Equal, is, form.number().cast_signed());
        self.need(same, ask);
        images
    }

    /// Puts a copy of that image, which is so many bytes from `images`, in the memory that comes next, and gives it as a value with the tag `t`; goes to `ask`
    /// if there is no room. `context` goes where that says.
    fn copy(&mut self, images: Value, at: usize, form: j8framework::Form, context: Option<(usize, Value)>, t: u8, ask: Block) -> Option<Value> {
        let (word, bytes) = (size_of::<u64>(), i64::try_from(form.words() * size_of::<u64>()).ok()?);
        let room = self.of_context(I64, MachineCtx::ROOM);
        let (start, limit) = (self.load(I64, room, Layout::ROOM_CURSOR), self.load(I64, room, Layout::ROOM_LIMIT));
        let left = self.b.ins().isub(limit, start);
        let fits = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, left, bytes);
        self.need(fits, ask);
        let end = self.b.ins().iadd_imm_s(start, bytes);
        self.store(end, room, Layout::ROOM_CURSOR);
        let from = self.load(I64, images, at + Image::WORDS);
        let special = [form.link(), form.context()].map(|at| at.map(|at| at / word));
        let mut i = 0;
        while i < form.words() {
            let pair = i + 1 < form.words() && !special.iter().flatten().any(|&s| s == i || s == i + 1);
            if pair || !special.contains(&Some(i)) {
                let copied = self.load(if pair { I64X2 } else { I64 }, from, i * word);
                self.store(copied, start, i * word);
            }
            i += if pair { 2 } else { 1 };
        }
        if let Some(link) = form.link() {
            let distance = self.load(I64, from, link);
            let to = self.b.ins().iadd(distance, start);
            self.store(to, start, link);
        }
        if let Some((to, context)) = context {
            self.store(context, start, to);
        }
        if t == ValueTag::OBJECT {
            let owner = self.of_context(I16, MachineCtx::OWNER);
            self.store(owner, start, Layout::ROOM_HEADER + Layout::OBJECT_OWNER);
        }
        // The collector finds objects by these.
        let block = i64::try_from(Layout::ROOM_BLOCK).ok()?;
        for first in [Some(0), (form.second > 0).then_some(usize::from(form.first) * word)].into_iter().flatten() {
            let object = self.b.ins().iadd_imm_s(start, i64::try_from(first).ok()?);
            let base = self.b.ins().band_imm_s(object, -block);
            let bit = self.b.ins().ushr_imm_u(object, 3);
            let one = self.b.ins().iconst(I64, 1);
            let bit_there = self.b.ins().ishl(one, bit);
            let place = self.b.ins().band_imm_s(object, block - 1);
            let place = self.b.ins().ushr_imm_u(place, 9);
            let place = self.b.ins().ishl_imm_u(place, 3);
            let place = self.b.ins().iadd(base, place);
            let before = self.load(I64, place, Layout::ROOM_STARTS);
            let after = self.b.ins().bor(before, bit_there);
            self.store(after, place, Layout::ROOM_STARTS);
        }
        let object = self.b.ins().iadd_imm_s(start, i64::try_from(Layout::ROOM_HEADER).ok()?);
        Some(self.b.ins().bxor_imm_s(object, (tag(t) << ValueBits::TAG_SHIFT).cast_signed()))
    }

    /// The address of the context in register `x`; goes to `ask` if there is none.
    fn context(&mut self, x: usize, ask: Block) -> Value {
        let (context, is) = self.address(x, ValueTag::CONTEXT);
        if is.is_some() {
            // Neither another kind of value nor zero.
            let before = self.b.ins().iadd_imm_s(context, -1);
            let some = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, before, (1 << ValueBits::TAG_SHIFT) - 1);
            self.need(some, ask);
        }
        context
    }

    /// The address of slot `i` of a context.
    fn slot(&mut self, context: Value, i: usize) -> Value {
        let boxed = self.load(I64, context, Layout::ENV_BOXED_PTR);
        let boxed = self.b.ins().iadd_imm_s(boxed, Layout::STORE_CELLS as i64);
        if i >= Layout::ENV_INLINE_SLOTS {
            return self.b.ins().iadd_imm_s(boxed, i64::try_from(i * Layout::CELL).unwrap_or(0));
        }
        let kind = self.load(I8, context, Layout::ENV_TAG);
        let inside = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::ENV_INLINE_TAG));
        let cells = self.b.ins().iadd_imm_s(context, i64::try_from(Layout::ENV_INLINE_CELLS).unwrap_or(0));
        let cells = self.b.ins().select(inside, cells, boxed);
        self.b.ins().iadd_imm_s(cells, i64::try_from(i * Layout::CELL).unwrap_or(0))
    }

    // ---- the instructions ----

    /// False if control does not go on to the next instruction.
    #[expect(clippy::too_many_lines, reason = "one arm per operation")]
    fn instruction(&mut self, w: Insn) -> Option<bool> {
        let op = w.op()?;
        let [d, x, y] = [w.d(), w.a(), w.b()].map(|r| self.first() + usize::from(r));
        let to = Shape::target(self.pc, w, op);
        let imm = |s: &mut Self| s.b.ins().f64const(f64::from(w.b().cast_signed()));
        if self.names.is_some() && !self.outlasts(w, op) {
            self.forget_named();
        }
        match op {
            // Not likely to be run, see `Inner::takes`.
            _ if self.inner.is_some() && !self.frames && Shape::calls(op) && !(Self::is_char_code(self.source, self.pc, w) || Self::of_math(self.source, self.pc, w).is_some()) => {
                self.call(op);
            }
            Op::Mov => {
                let known = self.known(x);
                let v = if let Some(float) = known.float { float } else { self.word(x) };
                self.put(d, v, self.known(x));
            }
            Op::LoadInt => self.put_constant(d, f64::from(w.imm32().cast_signed()).to_bits()),
            Op::LoadConst => match self.source.code.constants.get(w.imm32() as usize) {
                Some(Constant::Number(n)) => self.put_constant(d, if n.is_nan() { ValueBits::CANONICAL_NAN } else { n.to_bits() }),
                Some(Constant::String(_) | Constant::Utf16(_)) => {
                    let ask = self.cold();
                    let strings = match self.inner {
                        Some(inner) => inner.strings,
                        None => self.strings,
                    };
                    let handle = self.load(I64, strings, w.imm32() as usize * 8);
                    let made = self.b.ins().icmp_imm_s(IntCC::NotEqual, handle, 0);
                    self.need(made, ask);
                    let object = self.load(I64, handle, 0);
                    let address = i64::try_from(Layout::HANDLE_TO_DATA).ok()?;
                    let word = self.b.ins().iadd_imm_s(object, address + (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed());
                    self.word_or_ask(op, Some((d, word, Some(ValueTag::STRING))), None, ask);
                }
                _ => self.hand_over_for(op, d),
            },
            Op::LoadUndefined => self.put_constant(d, ValueBits::UNDEFINED),
            Op::LoadNull => self.put_constant(d, ValueBits::NULL),
            Op::LoadTrue => self.put_constant(d, ValueBits::TRUE),
            Op::LoadFalse => self.put_constant(d, ValueBits::FALSE),
            Op::LoadHole => self.put_constant(d, ValueBits::UNINIT),
            // ---- arithmetic ----
            Op::Add | Op::Sub | Op::Mul | Op::Div => {
                let (a, b) = (self.float(x), self.float(y));
                self.arithmetic(op, d, a, b, |s, a, b| match op {
                    Op::Add => s.b.ins().fadd(a, b),
                    Op::Sub => s.b.ins().fsub(a, b),
                    Op::Mul => s.b.ins().fmul(a, b),
                    _ => s.b.ins().fdiv(a, b),
                });
            }
            Op::AddImm => {
                let (a, b) = (self.float(x), self.b.ins().f64const(f64::from(w.imm16())));
                self.arithmetic(op, d, a, b, |s, a, b| s.b.ins().fadd(a, b));
            }
            Op::Neg => {
                let a = self.float(x);
                self.arithmetic(op, d, a, a, |s, a, _| s.b.ins().fneg(a));
            }
            // A number stays one until the parts of its template are joined.
            Op::ToNumber | Op::ToNumeric | Op::ToString | Op::ToName if self.known(x).number && (op != Op::ToName || y != 0) => {
                let float = self.float(x);
                self.put(d, float, self.known(x));
            }
            // A key stays one too, and else the interpreter also looks at the object.
            Op::ToString | Op::ToName if op == Op::ToString || y != 0 => {
                // Read before the common case parts from the others.
                let word = self.word(x);
                self.common_or_step(op, |s, other| {
                    // Strings and numbers stay what they are.
                    let (more, done) = (s.block(), s.block());
                    let number = s.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, word, ValueBits::BOXED_MIN.cast_signed());
                    s.b.ins().brif(number, done, &[], more, &[]);
                    s.b.switch_to_block(more);
                    let address = s.b.ins().bxor_imm_s(word, (tag(ValueTag::STRING) << ValueBits::TAG_SHIFT).cast_signed());
                    let is = s.is_address(address);
                    s.b.ins().brif(is, done, &[], other, &[]);
                    s.b.switch_to_block(done);
                    s.store(word, s.window, d * 8);
                    s.known.remove(&d);
                });
            }
            Op::CallRuntime if Runtime::from_u16(w.d()) == Some(Runtime::ArraysArePlain) => {
                self.common_or_step(op, |s, other| {
                    let proto = s.walks_own(other);
                    s.quiet(other);
                    s.store(proto, s.window, y * 8);
                });
                self.known.remove(&y);
            }
            Op::CallRuntime if Runtime::from_u16(w.d()) == Some(Runtime::TakeElements) => {
                self.word(y);
                self.common_or_step(op, |s, other| s.take_elements(y, usize::from(w.a()).saturating_sub(1), other));
            }
            Op::CallRuntime if Runtime::from_u16(w.d()) == Some(Runtime::JoinTemplate) && w.a() > 1 => self.common_or_step(op, |s, other| {
                let helper = s.helper(Helpers::JOIN);
                let count = s.b.ins().iconst(I32, i64::from(w.a()));
                let parts = s.b.ins().iadd_imm_s(s.window, i64::try_from(y * 8).unwrap_or(0));
                let word = s.native(s.find, helper, count, Some(parts));
                let made = s.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                s.need(made, other);
                s.store(word, s.window, y * 8);
                // The parts are not for anything else.
                s.known.retain(|&r, _| r < y);
            }),
            Op::CallRuntime if matches!(Runtime::from_u16(w.d()), Some(Runtime::InlineGeneratorGetResumeMode | Runtime::InlineGeneratorYieldResult)) => {
                let helper = self.helper(Helpers::YIELDS);
                let yields = self.b.ins().iconst(I32, i64::from(Runtime::from_u16(w.d()) == Some(Runtime::InlineGeneratorYieldResult)));
                let parts = self.b.ins().iadd_imm_s(self.window, i64::try_from(y * 8).unwrap_or(0));
                let word = self.native(self.find, helper, yields, Some(parts));
                self.store(word, self.window, y * 8);
                self.known.retain(|&r, _| r < y);
            }
            Op::CallRuntime if let Some(does) = Self::waits(w) => self.common_or_step(op, |s, other| {
                let helper = s.helper(Helpers::WAITING);
                let does = s.b.ins().iconst(I32, i64::from(does));
                let parts = s.b.ins().iadd_imm_s(s.window, i64::try_from(y * 8).unwrap_or(0));
                // Unlike others of its type it changes objects.
                let call = s.b.ins().call_indirect(s.find, helper, &[s.ctx, does, parts]);
                let word = s.b.inst_results(call)[0];
                let made = s.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                s.need(made, other);
                s.store(word, s.window, y * 8);
                s.known.retain(|&r, _| r < y);
            }),
            Op::CallRuntime if Runtime::from_u16(w.d()) == Some(Runtime::StepEntry) => self.common_or_step(op, |s, other| {
                let helper = s.helper(Helpers::ENTRY);
                let none = s.b.ins().iconst(I32, 0);
                let parts = s.b.ins().iadd_imm_s(s.window, i64::try_from(y * 8).unwrap_or(0));
                // Unlike others of its type it writes to registers.
                let call = s.b.ins().call_indirect(s.find, helper, &[s.ctx, none, parts]);
                let word = s.b.inst_results(call)[0];
                let made = s.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                s.need(made, other);
                s.store(word, s.window, y * 8);
                s.known.retain(|&r, _| r < y);
            }),
            Op::ToNumber if let Some(truth) = self.known(x).truth => {
                let int = self.b.ins().uextend(I32, truth);
                let float = self.b.ins().fcvt_from_uint(F64, int);
                self.put(d, float, Known { float: Some(float), int: Some(int), number: true, ..Known::default() });
            }
            Op::ToNumber | Op::ToNumeric => {
                let a = self.float(x);
                self.arithmetic(op, d, a, a, |_, a, _| a);
            }
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar | Op::Shr => {
                let ask = self.cold();
                // Read before the common case parts from the others.
                (self.float(x), self.float(y));
                let ((a, asks), (b, too)) = (self.low(x, ask), self.low(y, ask));
                self.integers(op, d, (a, b), (asks || too).then_some(ask), op == Op::Shr, |s, a, b| s.bitwise(op, a, b));
            }
            Op::AndImm | Op::OrImm | Op::XorImm | Op::ShlImm | Op::SarImm | Op::ShrImm => {
                let ask = self.cold();
                let (a, asks) = self.low(x, ask);
                let b = self.int(i32::from(w.imm16()));
                let unsigned = op == Op::ShrImm && w.imm16() & 31 == 0;
                self.integers(op, d, (a, b), asks.then_some(ask), unsigned, |s, a, b| s.bitwise(op, a, b));
            }
            Op::Not => {
                let ask = self.cold();
                let (a, asks) = self.low(x, ask);
                let b = self.int(-1);
                self.integers(op, d, (a, b), asks.then_some(ask), false, |s, a, b| s.b.ins().bxor(a, b));
            }
            // ---- comparisons ----
            Op::Slt => self.compare(op, d, FloatCC::LessThan, x, y),
            Op::Sle => self.compare(op, d, FloatCC::LessThanOrEqual, x, y),
            Op::Sgt => self.compare(op, d, FloatCC::GreaterThan, x, y),
            Op::Sge => self.compare(op, d, FloatCC::GreaterThanOrEqual, x, y),
            Op::Seq => self.equal(op, d, x, y, true),
            Op::Sne => self.equal(op, d, x, y, false),
            Op::JumpIfEq => self.equal_branch(op, x, y, true, to?)?,
            Op::JumpIfNe => self.equal_branch(op, x, y, false, to?)?,
            Op::JumpIfEqImm | Op::JumpIfNeImm => {
                // Only a number is the same as one.
                let (a, b) = (self.float(x), imm(self));
                let same = self.b.ins().fcmp(FloatCC::Equal, a, b);
                let cond = if op == Op::JumpIfEqImm { same } else { self.b.ins().bxor_imm_s(same, 1) };
                self.branch(cond, to?)?;
            }
            _ if let Some((cc, want, immediate)) = Self::ordering(op) => {
                let a = self.float(x);
                let b = if immediate { (None, imm(self)) } else { (Some(y), self.float(y)) };
                self.compare_branch(op, cc, want, (x, a), b, to?)?;
            }
            // ---- control flow ----
            Op::Jump | Op::JumpLong => {
                self.goto(to?)?;
                return Some(false);
            }
            Op::JumpLoop => {
                self.back(to?)?;
                return Some(false);
            }
            Op::LoopInc => self.count(x, y, to?)?,
            Op::JumpTable => self.switch(w, x)?,
            Op::Return if let Some(inner) = self.inner => {
                let (word, known) = if inner.construct { self.constructed(x, inner.win + 1) } else { (self.word(x), self.known(x)) };
                self.store(word, self.window, inner.ret * 8);
                self.known.insert(inner.ret, Known { word: Some(word), ..known });
                self.arrive(RETURNED);
                self.b.ins().jump(inner.end, &[BlockArg::Value(word)]);
                return Some(false);
            }
            Op::Return => {
                let word = self.word(x);
                if self.source.derived && self.known(x).tag != Some(tag(ValueTag::OBJECT)) {
                    // Nothing else may be returned, and the caller does not look.
                    let ask = self.cold();
                    let kind = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, kind, tag(ValueTag::OBJECT).cast_signed());
                    let next = self.block();
                    self.b.ins().brif(is, next, &[], ask, &[]);
                    self.b.switch_to_block(ask);
                    self.leave(op);
                    self.b.switch_to_block(next);
                }
                let pc = self.b.ins().iconst(I32, i64::try_from(self.pc).ok()?);
                self.b.ins().jump(self.done, &[pc, word].map(BlockArg::Value));
                return Some(false);
            }
            Op::Throw | Op::ReThrow | Op::Unreachable | Op::Abort | Op::StoreModule => {
                self.call(op);
                self.b.ins().jump(self.exit, &[]);
                return Some(false);
            }
            Op::GeneratorSwitch => {
                // Where to is in the frame.
                self.step(op);
                self.forget();
            }
            Op::JumpIfTrue | Op::JumpIfFalse => self.truth_branch(op, x, op == Op::JumpIfTrue, to?)?,
            Op::ToBoolean | Op::LogicalNot => self.truth_value(op, d, x, op == Op::ToBoolean),
            Op::JumpIfUndefined | Op::JumpIfNotUndefined | Op::JumpIfNull | Op::JumpIfNotNull => {
                let bits = if matches!(op, Op::JumpIfUndefined | Op::JumpIfNotUndefined) { ValueBits::UNDEFINED } else { ValueBits::NULL };
                let known = self.known(x);
                let same = match known {
                    Known { constant: Some(constant), .. } => Some(constant == bits),
                    Known { tag: Some(tag), .. } if tag != bits >> ValueBits::TAG_SHIFT => Some(false),
                    Known { number: true, .. } => Some(false),
                    _ => None,
                };
                if let Some(same) = same {
                    if same == matches!(op, Op::JumpIfUndefined | Op::JumpIfNull) {
                        self.goto(to?)?;
                        return Some(false);
                    }
                    return Some(true);
                }
                let word = self.word(x);
                let cc = if matches!(op, Op::JumpIfUndefined | Op::JumpIfNull) { IntCC::Equal } else { IntCC::NotEqual };
                let cond = self.b.ins().icmp_imm_s(cc, word, bits.cast_signed());
                self.branch(cond, to?)?;
            }
            Op::JumpIfNullish | Op::JumpIfNotNullish => {
                // `document.all` is neither, though `== null`.
                let word = self.word(x);
                let undefined = self.b.ins().icmp_imm_s(IntCC::Equal, word, ValueBits::UNDEFINED.cast_signed());
                let null = self.b.ins().icmp_imm_s(IntCC::Equal, word, ValueBits::NULL.cast_signed());
                let cond = self.b.ins().bor(undefined, null);
                let cond = if op == Op::JumpIfNullish { cond } else { self.b.ins().bxor_imm_s(cond, 1) };
                self.branch(cond, to?)?;
            }
            Op::JumpIfReceiver => {
                let (_, is) = self.address(x, ValueTag::OBJECT);
                let is = is.unwrap_or_else(|| self.b.ins().iconst(I8, 1));
                self.branch(is, to?)?;
            }
            Op::TestNull | Op::TestUndefined => {
                let word = self.word(x);
                let bits = if op == Op::TestNull { ValueBits::NULL } else { ValueBits::UNDEFINED };
                let truth = self.b.ins().icmp_imm_s(IntCC::Equal, word, bits.cast_signed());
                self.put_truth(d, truth);
            }
            Op::TestUndetectable => {
                let word = self.word(x);
                let truth = self.nullish(word);
                self.put_truth(d, truth);
            }
            Op::CheckHole | Op::CheckSuperCalled => {
                let known = self.known(d);
                if !known.number && !known.tag.is_some_and(|t| t != tag(ValueTag::UNINIT)) {
                    let word = self.word(d);
                    let hole = self.b.ins().icmp_imm_s(IntCC::Equal, word, ValueBits::UNINIT.cast_signed());
                    let (ask, next) = (self.cold(), self.block());
                    self.b.ins().brif(hole, ask, &[], next, &[]);
                    self.b.switch_to_block(ask);
                    self.call(op);
                    self.b.ins().jump(self.exit, &[]);
                    self.b.switch_to_block(next);
                }
            }
            // ---- objects ----
            Op::GetNamed if matches!(self.source.hint(self.pc), Hint::Accessor { .. }) => {
                let code = &self.source.code;
                let registers = code.registers.max(code.params.checked_add(2)?);
                self.merge_getter(d, x, self.first() + usize::from(registers), None)?;
                self.call_getter(d, x, w.a(), registers, w.d())?;
            }
            Op::GetNamed => self.get_named(d, x, usize::from(w.b())),
            Op::CallNamed => return self.call_named(w),
            Op::GetKeyed | Op::SetKeyed | Op::SetKeyedSloppy if let Some(kind) = self.source.kind(self.pc).filter(|&k| Self::numbers(k)) => {
                // Whatever else comes here may run a script.
                self.forget_named();
                if op == Op::GetKeyed {
                    self.get_number(op, d, x, y, kind)?
                } else {
                    self.set_number(op, d, x, y, kind)?
                };
            }
            Op::GetKeyed if Self::of_proxies(self.source, self.pc, op) => {
                self.forget_named();
                let code = &self.source.code;
                let registers = code.registers.max(code.params.checked_add(2)?);
                self.get_of_proxy([d, x, y], w.a(), registers, w.d())?;
            }
            Op::SetKeyed | Op::SetKeyedSloppy if Self::of_proxies(self.source, self.pc, op) => {
                let code = &self.source.code;
                let (registers, unread) = (code.registers.max(code.params.checked_add(2)?), code.unread());
                self.set_of_proxy([d, x, y], w.a(), registers, unread)?;
            }
            Op::GetKeyed if w.is_private() => {
                let (ask, far, found) = (self.cold(), self.cold(), self.block());
                let out = self.b.append_block_param(found, I64);
                let (object, key) = (self.word(x), self.word(y));
                let place = self.place_of(object, key, Layout::OBJECT_ORDINARY_BIT, false, far);
                let word = self.load(I64, place, 0);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(far);
                let word = self.keyed(x, y, ask);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(found);
                self.word_or_ask(op, Some((d, out, None)), None, ask);
            }
            Op::GetKeyed if self.takes_list(x, y) => {
                self.forget_named();
                let ask = self.cold();
                let place = self.element_again(x, y, Use::Read, ask)?;
                let word = self.load(I64, place, Layout::STORE_CELLS);
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            Op::GetKeyed => {
                let (ask, other, unknown, found) = (self.cold(), self.cold(), self.cold(), self.block());
                let out = self.b.append_block_param(found, I64);
                let object = self.word(x);
                let key = self.word(y);
                let named = self.named;
                let state = self.state();
                if named {
                    let usual = self.cold();
                    let at = self.place_named(object, key, usual)?;
                    let word = self.load(I64, at, 0);
                    self.data(word, usual);
                    self.b.ins().jump(found, &[BlockArg::Value(word)]);
                    self.b.switch_to_block(usual);
                }
                let (place, list) = self.element_in(x, y, Use::Read, other)?;
                let word = self.load(I64, place, Layout::STORE_CELLS);
                self.ahead_of(y, place, list);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(other);
                let tag = self.tag_of(y, unknown);
                let place = self.place_of(object, tag, Layout::OBJECT_ORDINARY_BIT, true, unknown);
                let word = self.load(I64, place, 0);
                self.data(word, unknown);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(unknown);
                self.unname();
                let far = self.cold();
                let word = self.character(x, y, far)?;
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(far);
                let word = self.keyed(x, y, ask);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                self.b.switch_to_block(found);
                if named {
                    self.restore(state);
                }
                self.word_or_ask(op, Some((d, out, None)), None, ask);
            }
            Op::SetKeyed if Layout::PLAIN_WRITES && w.is_private() => {
                let (ask, done) = (self.cold(), self.block());
                let word = self.word(d);
                let key = self.word(y);
                let tag = self.b.ins().bxor_imm_s(key, Places::WRITTEN_KEY.cast_signed());
                self.set_known(x, tag, Layout::OBJECT_ORDINARY_BIT, true, word, done, ask);
                // Sanderling: private keys are symbols, never array indices — skip `Launcher::append`.
                let ask = self.set_keyed_split([d, x, y], false, None, ask, done);
                self.b.switch_to_block(done);
                // The object keeps its shape, and no other property may be the same.
                self.word_or_ask(op, None, None, ask);
            }
            Op::SetKeyed | Op::SetKeyedSloppy if Layout::PLAIN_WRITES && self.takes_list(x, y) => {
                let ask = self.cold();
                let word = self.word(d);
                let place = self.element_again(x, y, Use::Write, ask)?;
                self.store(word, place, Layout::STORE_CELLS);
                self.word_or_ask(op, None, None, ask);
            }
            Op::SetKeyed | Op::SetKeyedSloppy | Op::SetInArrayLiteral if Layout::PLAIN_WRITES => {
                let (append, slowly, other, done) = (self.cold(), self.cold(), self.cold(), self.block());
                let word = self.word(d);
                self.word(x);
                self.word(y);
                // Sanderling: route `i == arr.len` straight to `Launcher::append` and string/object
                // `set_known` misses straight to `Helpers::SET_KEYED` (skipping redundant work on both paths).
                let place = self.element_write(x, y, other, append, slowly)?;
                self.store(word, place, Layout::STORE_CELLS);
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(other);
                if op == Op::SetInArrayLiteral {
                    self.b.ins().jump(slowly, &[]);
                } else {
                    let tag = self.tag_of(y, slowly);
                    let tag = self.b.ins().bxor_imm_s(tag, Places::WRITTEN_KEY.cast_signed());
                    self.set_known(x, tag, Layout::OBJECT_ORDINARY_BIT, true, word, done, slowly);
                }
                let ask = self.set_keyed_split([d, x, y], op == Op::SetInArrayLiteral, Some(append), slowly, done);
                self.b.switch_to_block(done);
                // It may have got the property, and others may be the same object.
                self.seen.values_mut().for_each(|seen| (seen.shape, seen.store, seen.marks) = (None, None, None));
                self.forget_globals();
                self.word_or_ask(op, None, None, ask);
            }
            Op::DefineKeyed if Layout::PLAIN_WRITES && w.is_private() => {
                let (ask, done) = (self.cold(), self.block());
                let word = self.word(d);
                let key = self.word(y);
                let tag = self.b.ins().bxor_imm_s(key, Places::DEFINED_KEY.cast_signed());
                // An array may have the same shape, but private fields elsewhere.
                self.set_known(x, tag, Layout::OBJECT_ORDINARY_BIT, false, word, done, ask);
                self.b.switch_to_block(done);
                // As for an assignment.
                self.seen.values_mut().for_each(|seen| (seen.shape, seen.store, seen.marks) = (None, None, None));
                self.forget_globals();
                self.word_or_ask(op, None, None, ask);
            }
            Op::IteratorNext => self.iterate(d, x, y)?,
            // Every function begins with one, also those that have no use for it.
            Op::ContextOf if !self.source.code.insns.iter().enumerate().any(|(pc, other)| pc != self.pc && [other.d(), other.a(), other.b()].contains(&w.d())) => {}
            // The functions of a script have none, and their registers for it are for other things soon.
            Op::ContextOf if let Some(inner) = self.inner.filter(|inner| inner.win == x) && !matches!(self.next_use(d), Some(Op::LoadContext | Op::StoreContext | Op::ContextUp)) => {
                let made = self.more();
                let word = self.b.append_block_param(made, I64);
                let context = self.load(I64, inner.closure, Layout::CLOSURE_ENV);
                self.context_or_none(context, made);
                self.b.switch_to_block(made);
                self.store(word, self.window, d * 8);
                self.known.insert(d, Known { word: Some(word), ..Known::default() });
            }
            Op::ContextOf if let Some(inner) = self.inner.filter(|inner| inner.win == x) => {
                let ask = self.cold();
                let context = self.load(I64, inner.closure, Layout::CLOSURE_ENV);
                let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, context, 0);
                self.need(some, ask);
                let word = self.b.ins().bxor_imm_s(context, (tag(ValueTag::CONTEXT) << ValueBits::TAG_SHIFT).cast_signed());
                self.word_or_ask(op, Some((d, word, Some(ValueTag::CONTEXT))), None, ask);
            }
            Op::ContextOf => {
                let (ask, look, made) = (self.cold(), self.cold(), self.more());
                let out = self.b.append_block_param(made, I64);
                // Whoever called the function has most likely said.
                let function = self.word(x);
                let known = self.of_context(I64, MachineCtx::KNOWN + InContext::FUNCTION);
                let same = self.b.ins().icmp(IntCC::Equal, known, function);
                self.need(same, look);
                let word = self.of_context(I64, MachineCtx::KNOWN + InContext::CONTEXT);
                self.b.ins().jump(made, &[BlockArg::Value(word)]);
                self.b.switch_to_block(look);
                let (object, is) = self.address(x, ValueTag::OBJECT);
                if let Some(is) = is {
                    self.need(is, ask);
                }
                let call = self.reference(object, Layout::OBJECT_CALL, ask);
                let kind = self.load(I8, call, 0);
                let closure = self.b.ins().icmp_imm_s(IntCC::Equal, kind, i64::from(Layout::FAST_CLOSURE_TAG));
                self.need(closure, ask);
                let context = self.load(I64, call, Layout::FAST_CLOSURE + Layout::CLOSURE_ENV);
                // What is done with a context throws without one.
                let sure = matches!(self.next_use(d), Some(Op::LoadContext | Op::StoreContext | Op::ContextUp)).then_some((d, ValueTag::CONTEXT));
                if sure.is_some() {
                    self.need(context, ask);
                }
                self.context_or_none(context, made);
                self.b.switch_to_block(made);
                let word = out;
                self.word_or_ask(op, Some((d, word, None)), sure, ask);
            }
            Op::LoadModule if w.imm32().cast_signed() < 0 => {
                let ask = self.cold();
                let word = self.import(ask)?;
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            Op::LoadGlobal | Op::LoadGlobalTypeof => {
                let ask = self.cold();
                let word = self.global(ask);
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            Op::CallGlobal => {
                let ask = self.cold();
                let word = self.global(ask);
                self.put(y, word, Known { word: Some(word), ..Known::default() });
                self.put_constant(y + 1, ValueBits::UNDEFINED);
                if self.takes_quick(w) {
                    let other = self.cold();
                    let before = self.state();
                    self.quick(w, word, y, other)?;
                    self.b.switch_to_block(other);
                    self.find_window();
                    self.restore(before);
                }
                return self.call_or_ask(op, w, ask);
            }
            Op::LooseEq => self.loosely_equal(op, d, x, y),
            Op::TypeOf => self.type_of(d, x),
            Op::Call if let Some(what) = Self::of_math(self.source, self.pc, w) => self.math(w, what)?,
            Op::Call if Self::is_char_code(self.source, self.pc, w) => {
                let word = self.word(y);
                let other = self.cold();
                let before = self.state();
                self.char_code(w, word, d, other)?;
                self.b.switch_to_block(other);
                self.restore(before);
                if self.inner.is_some() && !self.frames {
                    self.call(op);
                    self.forget_from(y, d);
                } else {
                    self.call_other(MachineCtx::CALL, w.b(), w.a(), w.d());
                }
            }
            Op::Call => {
                if let Some(asks) = self.only_asks(w) {
                    let word = self.word(y);
                    let other = self.cold();
                    let before = self.state();
                    self.ask_map(w, asks, word, d, other)?;
                    self.b.switch_to_block(other);
                    self.find_window();
                    self.restore(before);
                    self.unname();
                } else if self.takes_quick(w) {
                    let word = self.word(y);
                    let other = self.cold();
                    let before = self.state();
                    self.quick(w, word, d, other)?;
                    self.b.switch_to_block(other);
                    self.find_window();
                    self.restore(before);
                }
                if self.merge_all(y, usize::from(w.a()), d)? {
                    self.find_window();
                    self.leave(op);
                    return Some(false);
                }
                self.call_function(w, w.d());
                self.find_window();
                self.forget_from(y, d);
            }
            Op::CallSpread | Op::CallSpreadAmid | Op::CallArguments | Op::ApplyArguments | Op::ConstructSpread | Op::ConstructArguments | Op::ConstructForward => self.call_spread(op, w),
            Op::ArgumentsLength => {
                let frame = self.of_context(I64, MachineCtx::FRAME);
                let given = self.load(I64, frame, CallLayout::ARGC);
                let from = self.b.ins().iconst(I64, i64::from(w.b().cast_signed().max(0)));
                let more = self.b.ins().umax(given, from);
                let left = self.b.ins().isub(more, from);
                let left = self.b.ins().ireduce(I32, left);
                self.integers(op, d, (left, left), None, true, |_, n, _| n);
            }
            Op::ArgumentsAt => {
                let ask = self.cold();
                let key = self.word(x);
                let from = self.b.ins().iconst(I64, i64::from(w.b().cast_signed()));
                let helper = self.helper(Helpers::ARGUMENT);
                let word = self.native(self.answer, helper, from, Some(key));
                let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, word, ValueBits::UNINIT.cast_signed());
                self.need(there, ask);
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            // The interpreter has it there too in a frame with a header.
            Op::LoadNewTarget if self.source.derived => {
                let word = self.word(1);
                self.put(d, word, Known { word: Some(word), ..Known::default() });
            }
            Op::CheckSuperNotCalled if self.known(d).constant == Some(ValueBits::UNINIT) => {}
            Op::CheckSuperNotCalled => {
                let word = self.word(d);
                let hole = self.b.ins().icmp_imm_s(IntCC::Equal, word, ValueBits::UNINIT.cast_signed());
                let (ask, next) = (self.cold(), self.block());
                self.b.ins().brif(hole, next, &[], ask, &[]);
                self.b.switch_to_block(ask);
                self.call(op);
                self.b.ins().jump(self.exit, &[]);
                self.b.switch_to_block(next);
            }
            Op::CheckSuperConstructor if let Some(tag) = self.tag_of_place() => {
                let word = self.word(d);
                self.common_or_step(op, |s, other| {
                    let object = s.b.ins().bxor_imm_s(word, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
                    let rest = s.b.ins().ushr_imm_u(object, i64::from(ValueBits::TAG_SHIFT));
                    let is = s.b.ins().icmp_imm_s(IntCC::Equal, rest, 0);
                    s.need(is, other);
                    s.place_for(object, tag, other);
                });
            }
            Op::FindConstructor => {
                let word = self.word(x);
                self.common_or_step(op, |s, other| {
                    let object = s.b.ins().bxor_imm_s(word, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
                    let rest = s.b.ins().ushr_imm_u(object, i64::from(ValueBits::TAG_SHIFT));
                    let is = s.b.ins().icmp_imm_s(IntCC::Equal, rest, 0);
                    s.need(is, other);
                    s.class(object, Layout::OBJECT_ORDINARY_BIT, other);
                    let above = s.reference(object, Layout::OBJECT_PROTO, other);
                    let above = s.b.ins().bor_imm_s(above, (self::tag(ValueTag::OBJECT) << ValueBits::TAG_SHIFT).cast_signed());
                    let no = s.bits(ValueBits::FALSE);
                    s.store(no, s.window, d * 8);
                    s.store(above, s.window, (d + 1) * 8);
                });
                self.forget();
                self.put_constant(d, ValueBits::FALSE);
            }
            Op::Construct if self.construct(w).is_some() => {}
            Op::Construct => {
                self.call_other(MachineCtx::CONSTRUCT, w.b(), w.a(), w.d());
            }
            Op::Mod => {
                let (a, is_a) = self.natural(x);
                // The sign of the divisor makes no difference.
                let fixed = self.known(y).constant.filter(|&bits| bits < ValueBits::BOXED_MIN).map(|bits| f64::from_bits(bits).abs());
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a whole number in this range")]
                let (rest, fine) = if let Some(by) = fixed.filter(|by| by.fract() == 0.0 && (1.0..=f64::from(i32::MAX)).contains(by)) {
                    (self.rest_by(a, by as u32), is_a)
                } else {
                    let (b, is_b) = self.natural(y);
                    let one = self.int(1);
                    let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, b, 0);
                    let both = self.b.ins().band(is_a, is_b);
                    let divisor = self.b.ins().select(some, b, one);
                    (self.b.ins().urem(a, divisor), self.b.ins().band(both, some))
                };
                let made = self.b.ins().fcvt_from_uint(F64, rest);
                self.number_or_step(op, d, made, fine);
            }
            Op::SetNamed | Op::SetNamedSloppy if matches!(self.source.hint(self.pc), Hint::Accessor { .. }) => {
                let code = &self.source.code;
                let (registers, unread) = (code.registers.max(code.params.checked_add(2)?), code.unread());
                self.merge_getter(self.first() + usize::from(unread), x, self.first() + usize::from(registers), Some(d))?;
                self.call_setter(d, x, w.a(), registers, unread);
            }
            Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed => self.set_named(op, d, x),
            Op::LoadContext => {
                let ask = self.cold();
                let context = self.context(x, ask);
                let slot = self.slot(context, Self::env_index(w.b()));
                let word = self.load(I64, slot, 0);
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            Op::StoreContext if Layout::PLAIN_WRITES => {
                let ask = self.cold();
                let word = self.word(d);
                let context = self.context(x, ask);
                let slot = self.slot(context, Self::env_index(w.b()));
                self.store(word, slot, 0);
                self.word_or_ask(op, None, None, ask);
            }
            Op::ContextUp => {
                let ask = self.cold();
                let mut context = self.context(x, ask);
                for _ in 0..w.b() {
                    context = self.load(I64, context, Layout::ENV_PARENT);
                    let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, context, 0);
                    self.need(some, ask);
                }
                let word = self.b.ins().bxor_imm_s(context, (tag(ValueTag::CONTEXT) << ValueBits::TAG_SHIFT).cast_signed());
                self.word_or_ask(op, Some((d, word, Some(ValueTag::CONTEXT))), None, ask);
            }
            // ---- the interpreter's ----
            _ if to.is_some() => {
                let next = self.block();
                self.step_branch(op, to?, next)?;
                self.b.switch_to_block(next);
                self.find_window();
                self.forget();
            }
            Op::NewClosure | Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty => {
                if self.make(op, d, x, ValueTag::OBJECT).is_none() {
                    self.hand_over_for(op, d);
                    self.known.insert(d, Known { tag: Some(tag(ValueTag::OBJECT)), ..Known::default() });
                }
            }
            Op::NewFunctionContext | Op::NewBlockContext if self.make(op, d, x, ValueTag::CONTEXT).is_some() => {}
            // A square is what most powers are.
            Op::Exp if self.known(y).constant == Some(2f64.to_bits()) => {
                let a = self.float(x);
                self.arithmetic(op, d, a, a, |s, a, _| s.b.ins().fmul(a, a));
            }
            Op::Exp => {
                let (a, b) = (self.float(x), self.float(y));
                self.arithmetic(op, d, a, b, |s, a, b| {
                    let work = s.helper(Helpers::WORKS + Reads::Pow.work().unwrap_or(0) * size_of::<usize>());
                    let none = s.b.ins().f64const(f64::NAN);
                    let call = s.b.ins().call_indirect(s.work, work, &[a, b, none]);
                    s.reads(call);
                    let made = s.b.inst_results(call)[0];
                    // Anything to the power of 0 is 1, also what is no number.
                    let is = s.ordered(a);
                    s.b.ins().select(is, made, a)
                });
            }
            Op::LoadModule | Op::TestTypeOf | Op::NewFunctionContext | Op::NewBlockContext | Op::NewCatchContext | Op::NewWithContext => {
                self.hand_over_for(op, d);
            }
            Op::StoreGlobal | Op::StoreGlobalSloppy if Layout::PLAIN_WRITES => {
                let ask = self.cold();
                let word = self.word(d);
                let prepared = self.inner.map_or(self.prepared, |inner| inner.data);
                let place = self.global_place(prepared, true, ask)?;
                self.store(word, place, 0);
                self.forget_globals();
                self.word_or_ask(op, None, None, ask);
            }
            Op::SetKeyed | Op::SetKeyedSloppy | Op::StoreGlobal | Op::StoreGlobalSloppy | Op::StoreContext | Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral => {
                self.hand_over_quietly(op);
            }
            Op::IteratorStart => {
                let ask = self.cold();
                let word = if w.b() == 1 { self.walks_own(ask) } else { self.walked(x, ask) };
                let first = self.bits(0f64.to_bits());
                self.store(first, self.window, (d + 3) * 8);
                self.known.remove(&(d + 3));
                self.word_or_ask(op, Some((d, word, None)), None, ask);
                self.known.remove(&(d + 3));
            }
            Op::InstanceOf => {
                let ask = self.cold();
                let word = self.word(x);
                let tag = self.word(y);
                let (_, is) = self.address(y, ValueTag::OBJECT);
                if let Some(is) = is {
                    self.need(is, ask);
                }
                let (object, none, found) = (self.block(), self.block(), self.block());
                let out = self.b.append_block_param(found, I64);
                let high = self.b.ins().ushr_imm_u(word, i64::from(ValueBits::TAG_SHIFT));
                let is = self.b.ins().icmp_imm_s(IntCC::Equal, high, self::tag(ValueTag::OBJECT).cast_signed());
                self.b.ins().brif(is, object, &[], none, &[]);
                self.b.switch_to_block(none);
                let kind = self.b.ins().iconst(I64, i64::try_from(Places::NO_OBJECT).ok()?);
                self.place_for(kind, tag, ask);
                let no = self.bits(ValueBits::FALSE);
                self.b.ins().jump(found, &[BlockArg::Value(no)]);
                self.b.switch_to_block(object);
                let before = self.state();
                let place = self.place_of(word, tag, Layout::OBJECT_PLAIN_BIT | Layout::OBJECT_ARRAY_BIT, true, ask);
                let [word, at, want] = [Instance::IS, Instance::AT, Instance::WANT].map(|of| self.load(I64, place, of));
                // The function may have got another prototype.
                let now = self.load(I64, at, 0);
                let same = self.b.ins().icmp(IntCC::Equal, now, want);
                self.need(same, ask);
                self.b.ins().jump(found, &[BlockArg::Value(word)]);
                let ask = self.by_executor(Helpers::INSTANCE, [x, y], ask, found);
                self.b.switch_to_block(found);
                self.restore(before);
                self.word_or_ask(op, Some((d, out, Some(ValueTag::BOOL))), None, ask);
            }
            Op::In => {
                let (first, found) = (self.block(), self.block());
                let out = self.b.append_block_param(found, I64);
                let (key, object) = (self.word(x), self.word(y));
                let before = self.state();
                if w.is_private() {
                    self.place_of(object, key, Layout::OBJECT_ORDINARY_BIT, false, first);
                    let is = self.bits(ValueBits::TRUE);
                    self.b.ins().jump(found, &[BlockArg::Value(is)]);
                } else {
                    self.b.ins().jump(first, &[]);
                }
                let ask = self.by_executor(Helpers::HAS, [x, y], first, found);
                self.b.switch_to_block(found);
                self.restore(before);
                self.word_or_ask(op, Some((d, out, Some(ValueTag::BOOL))), None, ask);
            }
            Op::ToObject => {
                let ask = self.cold();
                let word = self.word(x);
                if let (_, Some(is)) = self.address(x, ValueTag::OBJECT) {
                    self.need(is, ask);
                }
                self.word_or_ask(op, Some((d, word, Some(ValueTag::OBJECT))), None, ask);
            }
            Op::ForInEnumerate => {
                let ask = self.cold();
                let of = self.word(x);
                let helper = self.helper(Helpers::NAMES);
                let names = self.native(self.answer, helper, of, Some(of));
                let there = self.b.ins().icmp_imm_s(IntCC::NotEqual, names, ValueBits::UNINIT.cast_signed());
                self.need(there, ask);
                self.word_or_ask(op, Some((d, names, None)), None, ask);
            }
            // The names are in an array that no script has seen.
            Op::ForInPrepare => {
                let ask = self.cold();
                let names = self.word(x);
                let (object, is) = self.address(x, ValueTag::OBJECT);
                if let Some(is) = is {
                    self.need(is, ask);
                }
                self.class(object, Layout::OBJECT_ARRAY_BIT, ask);
                let many = self.load(I32, object, Layout::ARRAY_LEN);
                let many = self.b.ins().fcvt_from_uint(F64, many);
                self.store(names, self.window, (d + 1) * 8);
                self.store(many, self.window, (d + 2) * 8);
                for r in [d + 1, d + 2] {
                    self.known.remove(&r);
                }
                self.word_or_ask(op, Some((d, names, None)), None, ask);
            }
            // The name is one of those that the loop goes through, if the object still has it.
            Op::ForInNext => {
                let ask = self.cold();
                let object = self.word(x);
                let place = self.element(y + 1, y + 3, Use::ReadWhole, ask)?;
                let name = self.load(I64, place, Layout::STORE_CELLS);
                let cell = self.place_of(object, name, Layout::OBJECT_ORDINARY_BIT, false, ask);
                let Named { object: of, name: found, place } = self.names?;
                self.b.def_var(of, object);
                self.b.def_var(place, cell);
                self.word_or_ask(op, Some((d, name, None)), None, ask);
                let name = self.word(d);
                self.b.def_var(found, name);
                self.named = true;
            }
            Op::GetNamedSuper => {
                let ask = self.cold();
                let word = self.inherited(x, ask);
                self.word_or_ask(op, Some((d, word, None)), None, ask);
            }
            _ => self.hand_over(op),
        }
        Some(true)
    }

    fn env_index(slot: u16) -> usize {
        usize::from(slot).saturating_sub(Context::MIN_SLOTS as usize)
    }

    fn bitwise(&mut self, op: Op, a: Value, b: Value) -> Value {
        match op {
            Op::And | Op::AndImm => self.b.ins().band(a, b),
            Op::Or | Op::OrImm => self.b.ins().bor(a, b),
            Op::Xor | Op::XorImm => self.b.ins().bxor(a, b),
            Op::Shl | Op::ShlImm => self.b.ins().ishl(a, b),
            Op::Sar | Op::SarImm => self.b.ins().sshr(a, b),
            _ => self.b.ins().ushr(a, b),
        }
    }

    /// The comparison a branch makes, whether it goes when that is true, and whether with a number in the instruction.
    fn ordering(op: Op) -> Option<(FloatCC, bool, bool)> {
        use FloatCC::{GreaterThan as Gt, GreaterThanOrEqual as Ge, LessThan as Lt, LessThanOrEqual as Le};
        Some(match op {
            Op::JumpIfLt => (Lt, true, false),
            Op::JumpIfLe => (Le, true, false),
            Op::JumpIfGt => (Gt, true, false),
            Op::JumpIfGe | Op::JumpIfForInDone => (Ge, true, false),
            Op::JumpIfNotLt => (Lt, false, false),
            Op::JumpIfNotLe => (Le, false, false),
            Op::JumpIfNotGt => (Gt, false, false),
            Op::JumpIfNotGe => (Ge, false, false),
            Op::JumpIfLtImm => (Lt, true, true),
            Op::JumpIfLeImm => (Le, true, true),
            Op::JumpIfGtImm => (Gt, true, true),
            Op::JumpIfGeImm => (Ge, true, true),
            Op::JumpIfNotLtImm => (Lt, false, true),
            Op::JumpIfNotLeImm => (Le, false, true),
            Op::JumpIfNotGtImm => (Gt, false, true),
            Op::JumpIfNotGeImm => (Ge, false, true),
            _ => return None,
        })
    }

    /// Adds one to register `x` and takes the back edge if it is less than register `y`.
    fn count(&mut self, x: usize, y: usize, to: usize) -> Option<()> {
        let (a, limit) = (self.float(x), self.float(y));
        let one = self.b.ins().f64const(1.0);
        let next = self.b.ins().fadd(a, one);
        let (again, on) = (self.block(), self.block());
        // A limit that is no number is not reached, but one that is an object may have to be asked.
        if self.fact(x) < Fact::Count || !self.known(y).number {
            let ordered = self.b.ins().fcmp(FloatCC::Ordered, next, limit);
            let fast = self.block();
            self.unless(ordered, fast);
            self.step_branch(Op::LoopInc, to, on)?;
            self.b.switch_to_block(fast);
        }
        self.store(next, self.window, x * 8);
        let less = self.b.ins().fcmp(FloatCC::LessThan, next, limit);
        self.b.ins().brif(less, again, &[], on, &[]);
        self.b.switch_to_block(again);
        self.back(to)?;
        self.b.switch_to_block(on);
        self.forget();
        Some(())
    }

    fn switch(&mut self, w: Insn, x: usize) -> Option<()> {
        let Some(Constant::JumpTable(cases)) = self.source.code.constants.get(usize::from(w.b())) else { return None };
        let next = self.block();
        let float = self.float(x);
        let (n, is) = self.small(float);
        self.need(is, next);
        let case = self.b.ins().iadd_imm_s(n, -i64::from(w.d().cast_signed()));
        let within = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, case, i64::try_from(cases.len()).ok()?);
        self.need(within, next);
        let blocks = cases.iter().map(|&o| if o == u32::MAX { Some(next) } else { self.toward(Shape::at(self.pc, i64::from(o))?) }).collect::<Option<Vec<_>>>()?;
        self.table(case, &blocks, next);
        self.b.switch_to_block(next);
        Some(())
    }
}
