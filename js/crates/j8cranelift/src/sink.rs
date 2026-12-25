//! Writes registers to the window only where somebody may look: a function that was merged is over before that mostly, and what is written there is
//! written again.
//!
//! [`crate::script::Script`] writes all that an instruction makes to its register in the window at once. What reads it there but the code itself, which has
//! the value, are the executor, a collection and other functions; all of them are behind a call or a return. So a write can wait until one of these comes,
//! or for good if the register is written again or of no use before. Most of them are on ways that are hardly ever taken, which then have the writes.
//!
//! Whoever looks finds the same in all registers of use as without this. In the others there is what was there before: a value too, as only what comes
//! after the function's first instruction waits. Those before fill all of its registers.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::types::{F64, I64, I64X2};
use cranelift_codegen::ir::{Block, BlockArg, Function, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode, Type, Value};

use crate::window::{Does, Window, order};

/// What the code says of itself.
#[derive(Default)]
pub struct Marks {
    /// The number of the function's first instruction for a register that may be written later.
    pub start: usize,
    /// Blocks at whose start all registers from the first place on are of no use to anybody, but the one at the second.
    pub over: Vec<(Block, i32, i32)>,
    /// The block with the return after which nobody looks at the function's registers.
    pub done: Option<Block>,
    /// The calls that write to no register.
    pub reads: HashSet<Inst>,
}

/// What a register has.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Has {
    Value(Value),
    Bits(u64),
}

/// What is known of a register: what it has, or is to have if that still has to be written.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
struct Now {
    has: Option<Has>,
    waits: bool,
}

/// What an instruction does to registers, each by its number.
enum Step {
    /// A write that can wait.
    Late(Inst, usize, Has),
    /// One that cannot.
    Write(usize, Has),
    Read(Inst, usize, Type),
    /// Somebody may look at all of them, and write to them if the second is so.
    Look(Inst, bool),
    /// The registers from here on are of no use but one.
    Over(i32, i32),
}

struct Part {
    block: Block,
    before: Vec<usize>,
    after: Vec<usize>,
    steps: Vec<Step>,
    /// At the start and the end; nothing before the block was gone through.
    first: Option<Vec<Now>>,
    last: Vec<Now>,
    /// Whether somebody may look at what is in memory at the start before it is written.
    live: Vec<bool>,
}

/// Has the writes of `func` wait.
pub fn sink(func: &mut Function, marks: &Marks) {
    /// The most work to do for a function, blocks times registers, and the most often.
    const MOST: usize = 1 << 22;
    const ROUNDS: usize = 24;
    let cfg = ControlFlowGraph::with_function(func);
    let Some(entry) = func.layout.entry_block() else { return };
    let order = order(&cfg, entry);
    let window = Window::new(func, &order);
    let mut sink = Sink { window, places: Vec::new(), numbers: HashMap::new(), given: HashMap::new() };
    let mut parts = sink.parts(&cfg, &order, marks);
    if sink.places.len() * order.len() > MOST || !parts.iter().flat_map(|part| &part.steps).any(|step| matches!(step, Step::Late(..))) {
        return;
    }
    sink.give(&order);
    if !(0..ROUNDS).any(|_| !sink.know(&mut parts)) {
        return;
    }
    sink.live(&mut parts);
    sink.write(&parts);
}

struct Sink<'f> {
    window: Window<'f>,
    /// The registers that something is written to or read from, by where they are in the window, and the other way round.
    places: Vec<i32>,
    numbers: HashMap<i32, usize>,
    /// By block: the parameters, and what each way there gives for them by the block that it comes from. None if one comes from there twice.
    given: HashMap<Block, (Vec<Value>, HashMap<Block, Option<Vec<Value>>>)>,
}

impl Sink<'_> {
    fn number(&mut self, at: i32) -> usize {
        *self.numbers.entry(at).or_insert_with(|| {
            self.places.push(at);
            self.places.len() - 1
        })
    }

    /// What `v` is.
    fn has(&self, v: Value) -> Has {
        let dfg = &self.window.func.dfg;
        let v = dfg.resolve_aliases(v);
        match dfg.value_def(v).inst().map(|made| dfg.insts[made]) {
            Some(InstructionData::UnaryImm { opcode: Opcode::Iconst, imm }) if dfg.value_type(v) == I64 => Has::Bits(imm.bits().cast_unsigned()),
            _ => Has::Value(v),
        }
    }

    fn parts(&mut self, cfg: &ControlFlowGraph, order: &[Block], marks: &Marks) -> Vec<Part> {
        let number: HashMap<Block, usize> = order.iter().copied().zip(0..).collect();
        let mut parts = Vec::with_capacity(order.len());
        // Whether the pinned register is the window at the end of each: it is moved on for a call.
        let mut own: Vec<bool> = Vec::with_capacity(order.len());
        for &block in order {
            let before: Vec<usize> = cfg.pred_iter(block).filter_map(|pred| number.get(&pred.block).copied()).collect();
            let mut here = before.iter().all(|&from| own.get(from).is_none_or(|&own| own));
            let after = cfg.succ_iter(block).filter_map(|to| number.get(&to).copied()).collect();
            let cold = self.window.func.layout.is_cold(block);
            let mut steps: Vec<Step> = marks.over.iter().filter(|over| over.0 == block).map(|&(_, from, but)| Step::Over(from, but)).collect();
            let insts: Vec<Inst> = self.window.func.layout.block_insts(block).collect();
            for inst in insts {
                if let Some(own) = self.window.owns(inst) {
                    steps.push(Step::Look(inst, false));
                    here = own;
                    continue;
                }
                let late = here && !cold && inst.as_u32() as usize >= marks.start;
                match self.window.does(inst) {
                    Does::Writes(at, v) => {
                        let (r, v) = (self.number(at), self.has(v));
                        steps.push(if late { Step::Late(inst, r, v) } else { Step::Write(r, v) });
                    }
                    Does::Fills(at, v) => {
                        let v = v.map_or_else(Has::Bits, |v| self.has(v));
                        for at in [at, at + 8] {
                            let r = self.number(at);
                            steps.push(if late { Step::Late(inst, r, v) } else { Step::Write(r, v) });
                        }
                    }
                    Does::Reads(at, ty) => {
                        let r = self.number(at);
                        steps.push(Step::Read(inst, r, ty));
                    }
                    Does::Runs => steps.push(Step::Look(inst, !marks.reads.contains(&inst))),
                    Does::Nothing => {
                        let dfg = &self.window.func.dfg;
                        let data = dfg.insts[inst];
                        if data.opcode().is_return() {
                            steps.push(if marks.done == Some(block) { Step::Over(i32::MIN, i32::MIN) } else { Step::Look(inst, false) });
                        } else if data.opcode().can_load() && dfg.inst_args(inst).iter().any(|&v| self.window.is_near(v)) {
                            steps.push(Step::Look(inst, false));
                        }
                    }
                }
            }
            own.push(here);
            parts.push(Part { block, before, after, steps, first: None, last: Vec::new(), live: Vec::new() });
        }
        parts
    }

    fn give(&mut self, order: &[Block]) {
        let dfg = &self.window.func.dfg;
        for &block in order {
            let params = dfg.block_params(block);
            if !params.is_empty() {
                self.given.insert(block, (params.to_vec(), HashMap::new()));
            }
        }
        for &block in order {
            let Some(last) = self.window.func.layout.last_inst(block) else { continue };
            for call in dfg.insts[last].branch_destination(&dfg.jump_tables, &dfg.exception_tables) {
                let Some((_, given)) = self.given.get_mut(&call.block(&dfg.value_lists)) else { continue };
                let args: Option<Vec<Value>> = call.args(&dfg.value_lists).map(|arg| if let BlockArg::Value(v) = arg { Some(dfg.resolve_aliases(v)) } else { None }).collect();
                given.entry(block).and_modify(|all| *all = None).or_insert(args);
            }
        }
    }

    /// Goes through all blocks once. False if nothing is new.
    fn know(&self, parts: &mut [Part]) -> bool {
        let mut new = false;
        for i in 0..parts.len() {
            let first = self.first(parts, i);
            if parts[i].first.as_ref() == Some(&first) {
                continue;
            }
            new = true;
            let mut now = first.clone();
            for step in &parts[i].steps {
                self.pass(step, &mut now);
            }
            parts[i].first = Some(first);
            parts[i].last = now;
        }
        new
    }

    /// What is known at the start of a block, by what is at the end of those before it that were gone through.
    fn first(&self, parts: &[Part], i: usize) -> Vec<Now> {
        let nothing = vec![Now::default(); self.places.len()];
        let before: Vec<&Part> = parts[i].before.iter().map(|&from| &parts[from]).filter(|part| part.first.is_some()).collect();
        let Some((one, others)) = before.split_first() else { return nothing };
        if i == 0 {
            return nothing;
        }
        let given = self.given.get(&parts[i].block);
        // By parameter, what each of the blocks before gives.
        let given: Vec<(Value, Vec<Has>)> = given.map_or_else(Vec::new, |(params, given)| {
            let all: Option<Vec<&Vec<Value>>> = before.iter().map(|part| given.get(&part.block)?.as_ref()).collect();
            all.map_or_else(Vec::new, |all| params.iter().enumerate().map(|(n, &param)| (param, all.iter().map(|given| self.has(given[n])).collect())).collect())
        });
        let mut first = nothing;
        for (r, now) in first.iter_mut().enumerate() {
            let Some(has) = one.last[r].has else { continue };
            if others.iter().any(|part| part.last[r].has.is_none()) {
                continue;
            }
            let same = others.iter().all(|part| part.last[r].has == Some(has));
            let param = given.iter().find(|(_, given)| before.iter().zip(given).all(|(part, &v)| part.last[r].has == Some(v)));
            let has = match param {
                // A constant is better as such.
                Some(&(param, _)) if !(same && matches!(has, Has::Bits(_))) => Has::Value(param),
                _ if same => has,
                _ => continue,
            };
            *now = Now { has: Some(has), waits: before.iter().any(|part| part.last[r].waits) };
        }
        first
    }

    fn pass(&self, step: &Step, now: &mut [Now]) {
        match *step {
            Step::Late(_, r, v) => now[r] = Now { has: Some(v), waits: true },
            Step::Write(r, v) => now[r] = Now { has: Some(v), waits: false },
            Step::Read(inst, r, _) => {
                if now[r].has.is_none() {
                    now[r].has = Some(Has::Value(self.window.func.dfg.first_result(inst)));
                }
            }
            Step::Look(_, writes) => {
                for now in now {
                    now.waits = false;
                    if writes {
                        now.has = None;
                    }
                }
            }
            Step::Over(from, but) => {
                for (now, &at) in now.iter_mut().zip(&self.places) {
                    if at >= from && at != but {
                        *now = Now::default();
                    }
                }
            }
        }
    }

    fn live(&self, parts: &mut [Part]) {
        for part in &mut *parts {
            part.live = vec![false; self.places.len()];
        }
        let mut more = true;
        while more {
            more = false;
            for i in (0..parts.len()).rev() {
                let mut live = vec![false; self.places.len()];
                for &to in &parts[i].after {
                    live.iter_mut().zip(&parts[to].live).for_each(|(live, &there)| *live |= there);
                }
                for step in parts[i].steps.iter().rev() {
                    match *step {
                        Step::Late(_, r, _) | Step::Write(r, _) => live[r] = false,
                        Step::Read(_, r, _) => live[r] = true,
                        Step::Look(..) => live.fill(true),
                        Step::Over(from, but) => live.iter_mut().zip(&self.places).filter(|&(_, &at)| at >= from && at != but).for_each(|(live, _)| *live = false),
                    }
                }
                if live != parts[i].live {
                    parts[i].live = live;
                    more = true;
                }
            }
        }
    }

    /// Puts the writes where they are to be, and takes them from where they were.
    fn write(&mut self, parts: &[Part]) {
        let mut gone = HashSet::new();
        let mut dropped = Vec::new();
        for part in parts {
            let mut now = part.first.clone().unwrap_or_default();
            for step in &part.steps {
                match *step {
                    Step::Look(inst, _) => {
                        let all: Vec<(usize, Has)> = now.iter().enumerate().filter(|(_, now)| now.waits).filter_map(|(r, now)| Some((r, now.has?))).collect();
                        self.put(inst, all);
                    }
                    Step::Late(inst, r, _) => {
                        if cfg!(debug_assertions) {
                            self.mark(inst, self.places[r]);
                        }
                        if gone.insert(inst) {
                            dropped.push(inst);
                        }
                    }
                    Step::Read(inst, r, ty) if now[r].waits => {
                        let v = match now[r].has {
                            Some(Has::Bits(bits)) => FuncCursor::new(self.window.func).at_inst(inst).ins().iconst(I64, bits.cast_signed()),
                            Some(Has::Value(v)) => v,
                            None => unreachable!("what waits is known"),
                        };
                        let v = self.window.typed(inst, v, ty);
                        let read = self.window.func.dfg.first_result(inst);
                        self.window.func.dfg.clear_results(inst);
                        self.window.func.dfg.change_to_alias(read, v);
                        self.window.func.layout.remove_inst(inst);
                    }
                    Step::Read(..) | Step::Write(..) | Step::Over(..) => {}
                }
                self.pass_read(step, &mut now);
            }
        }
        for inst in dropped {
            self.window.func.layout.remove_inst(inst);
        }
        // Then the ways where nothing waits any more, though it did before.
        let mut there: HashMap<(Block, Vec<BlockArg>, Vec<(usize, Has)>), Block> = HashMap::new();
        for part in parts {
            let Some(last) = self.window.func.layout.last_inst(part.block) else { continue };
            let dfg = &self.window.func.dfg;
            let to: Vec<Block> = dfg.insts[last].branch_destination(&dfg.jump_tables, &dfg.exception_tables).iter().map(|call| call.block(&dfg.value_lists)).collect();
            let single = to.len() == 1;
            for (n, to) in to.into_iter().enumerate() {
                let Some(after) = part.after.iter().map(|&i| &parts[i]).find(|after| after.block == to) else { continue };
                let Some(first) = &after.first else { continue };
                let all: Vec<(usize, Has)> = part.last.iter().enumerate().filter(|&(r, now)| now.waits && !first[r].waits && after.live[r]).filter_map(|(r, now)| Some((r, now.has?))).collect();
                if all.is_empty() {
                    continue;
                }
                if single {
                    self.put(last, all);
                    continue;
                }
                let dfg = &self.window.func.dfg;
                let args: Vec<BlockArg> = dfg.insts[last].branch_destination(&dfg.jump_tables, &dfg.exception_tables)[n].args(&dfg.value_lists).collect();
                let key = (to, args, all);
                if let Some(&between) = there.get(&key) {
                    let dfg = &mut self.window.func.dfg;
                    let call = &mut dfg.insts[last].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)[n];
                    call.clear(&mut dfg.value_lists);
                    call.set_block(between, &mut dfg.value_lists);
                    continue;
                }
                let jump = self.window.between(part.block, last, n, to);
                self.put(jump, key.2.clone());
                if let Some(between) = self.window.func.layout.inst_block(jump) {
                    there.insert(key, between);
                }
            }
        }
    }

    /// As [`Self::pass`], once what is read is no longer read.
    fn pass_read(&self, step: &Step, now: &mut [Now]) {
        if !matches!(step, Step::Read(_, r, _) if now[*r].has.is_some()) {
            self.pass(step, now);
        }
    }

    /// Puts a number that no program has where `inst` wrote, so that tests find who looks there though the register is said to be of no use.
    fn mark(&mut self, inst: Inst, place: i32) {
        const MARK: f64 = -7.654_321e-77;
        let mut at = FuncCursor::new(self.window.func).at_inst(inst);
        let window = at.ins().get_pinned_reg(I64);
        let v = at.ins().iconst(I64, MARK.to_bits().cast_signed());
        at.ins().store(MemFlagsData::trusted(), v, window, place);
    }

    /// Writes these before `inst`: two at a time where they are next to each other and the same.
    fn put(&mut self, inst: Inst, mut all: Vec<(usize, Has)>) {
        if all.is_empty() {
            return;
        }
        all.sort_by_key(|&(r, _)| self.places[r]);
        let func = &mut *self.window.func;
        let mut at = FuncCursor::new(func).at_inst(inst);
        at.use_srcloc(inst);
        let window = at.ins().get_pinned_reg(I64);
        let trusted = MemFlagsData::trusted();
        let mut left = &all[..];
        while let Some((&(r, has), rest)) = left.split_first() {
            left = rest;
            let place = self.places[r];
            match has {
                Has::Value(v) => {
                    debug_assert!(matches!(at.func.dfg.value_type(v), I64 | F64), "a word");
                    at.ins().store(trusted, v, window, place);
                }
                Has::Bits(bits) => {
                    if let Some((&(next, also), rest)) = left.split_first()
                        && also == has
                        && self.places[next] == place + 8
                    {
                        left = rest;
                        let two = at.func.dfg.constants.insert([bits.to_le_bytes(); 2].concat().into());
                        let two = at.ins().vconst(I64X2, two);
                        at.ins().store(trusted, two, window, place);
                    } else {
                        let v = at.ins().iconst(I64, bits.cast_signed());
                        at.ins().store(trusted, v, window, place);
                    }
                }
            }
        }
    }
}
