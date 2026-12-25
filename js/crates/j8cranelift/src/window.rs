//! Keeps the registers of a script's function in those of the processor where ways come together, above all at the start of a loop.
//!
//! [`crate::script::Script`] writes what an instruction makes to its register in the window, and goes on with the value itself as long as there is one way
//! only. Where two come together it reads the window again unless both have the same value. That is right, but a loop's variables then go through memory
//! in each round, and the next round waits for that. Here, each such place is given the values from all ways that it can come from. A way on which something
//! else ran, that may have written to the window, reads it there; those are mostly cold. All that was written still is.
//!
//! The window is what the pinned register says, and only what is read or written through that value itself is a register at a known place. What goes through
//! an address that is made from it may be any register, as may what a call does. Nothing else in memory is one.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::types::{F64, I64, I64X2};
use cranelift_codegen::ir::{Block, BlockArg, Function, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode, Type, Value};

/// Registers by their number among those that the function reads.
type Set = Vec<u64>;

fn has(set: &[u64], r: usize) -> bool {
    set[r / 64] >> (r % 64) & 1 != 0
}

fn add(set: &mut [u64], r: usize) {
    set[r / 64] |= 1 << (r % 64);
}

/// What an instruction is to the window.
pub enum Does {
    Nothing,
    Writes(i32, Value),
    /// Writes the same to this one and the next: a value, or a constant that is not one yet.
    Fills(i32, Result<Value, u64>),
    /// This one, by a value of this type.
    Reads(i32, Type),
    /// It may write any.
    Runs,
}

/// A block, by what it does to registers.
struct Part {
    block: Block,
    cold: bool,
    /// The blocks before and after it, by their number, without those that nothing leads to.
    before: Vec<usize>,
    after: Vec<usize>,
    /// Whether the pinned register is that of the window at its end, and not of a call inside.
    own: bool,
    /// Read before anything else happens to them.
    wants: Set,
    /// Those of them that are read as numbers, and those that are as words, for more than to be copied.
    floats: Set,
    words: Set,
    /// Known at the end, whatever was at the start.
    leaves: Set,
    /// Neither written nor lost.
    keeps: Set,
    /// Known at the start: with more than one way there, by a parameter.
    known: Set,
}

/// Gives the values of registers to where ways come together.
pub fn carry(func: &mut Function) {
    /// The most work to do for a function: blocks times registers.
    const MOST: usize = 1 << 22;
    let cfg = ControlFlowGraph::with_function(func);
    let Some(entry) = func.layout.entry_block() else { return };
    let order = order(&cfg, entry);
    drop_others(func, &order);
    let window = Window::new(func, &order);
    if window.slots.is_empty() || window.places.len() * order.len() > MOST {
        return;
    }
    let mut parts = window.parts(&cfg, &order);
    window.want(&mut parts);
    window.know(&mut parts);
    if parts.iter().any(|part| part.before.len() > 1 && part.known.iter().any(|&word| word != 0)) {
        window.give(&parts);
    }
}

/// Takes away the blocks that control never gets to: they would have to give what the others do.
fn drop_others(func: &mut Function, order: &[Block]) {
    let order: HashSet<&Block> = order.iter().collect();
    let others: Vec<Block> = func.layout.blocks().filter(|block| !order.contains(block)).collect();
    for block in others {
        while let Some(inst) = func.layout.first_inst(block) {
            func.layout.remove_inst(inst);
        }
        func.layout.remove_block(block);
    }
}

/// The blocks that control gets to, each after those before it but for loops.
pub fn order(cfg: &ControlFlowGraph, entry: Block) -> Vec<Block> {
    let mut seen = HashSet::from([entry]);
    let mut stack = vec![(entry, cfg.succ_iter(entry))];
    let mut done = Vec::new();
    while let Some((block, next)) = stack.last_mut() {
        if let Some(to) = next.next() {
            if seen.insert(to) {
                stack.push((to, cfg.succ_iter(to)));
            }
        } else {
            done.push(*block);
            stack.pop();
        }
    }
    done.reverse();
    done
}

pub struct Window<'f> {
    pub func: &'f mut Function,
    /// The values that are the window's address.
    is: HashSet<Value>,
    /// Those that are made from it.
    near: HashSet<Value>,
    /// The registers that are read, by where they are in the window, and the other way round.
    slots: HashMap<i32, usize>,
    places: Vec<i32>,
    /// Those that numbers are written to.
    numbers: Set,
}

impl<'f> Window<'f> {
    pub fn new(func: &'f mut Function, order: &[Block]) -> Self {
        let mut window = Self { func, is: HashSet::new(), near: HashSet::new(), slots: HashMap::new(), places: Vec::new(), numbers: Vec::new() };
        for &block in order {
            for inst in window.func.layout.block_insts(block) {
                let dfg = &window.func.dfg;
                let data = dfg.insts[inst];
                if data.opcode() == Opcode::GetPinnedReg {
                    window.is.insert(dfg.first_result(inst));
                } else if !data.opcode().can_load()
                    && !data.opcode().is_call()
                    && dfg.inst_args(inst).iter().map(|&v| dfg.resolve_aliases(v)).any(|v| window.is.contains(&v) || window.near.contains(&v))
                {
                    window.near.extend(dfg.inst_results(inst));
                }
            }
        }
        for &block in order {
            for inst in window.func.layout.block_insts(block) {
                if let Does::Reads(at, _) = window.does(inst)
                    && !window.slots.contains_key(&at)
                {
                    window.slots.insert(at, window.places.len());
                    window.places.push(at);
                }
            }
        }
        window.numbers = vec![0; window.places.len().div_ceil(64)];
        for &block in order {
            for inst in window.func.layout.block_insts(block) {
                if let Does::Writes(at, v) = window.does(inst)
                    && window.func.dfg.value_type(v) == F64
                    && let Some(&r) = window.slots.get(&at)
                {
                    add(&mut window.numbers, r);
                }
            }
        }
        window
    }

    /// Whether `v` is an address in the window, or its own.
    pub fn is_near(&self, v: Value) -> bool {
        let v = self.func.dfg.resolve_aliases(v);
        self.is.contains(&v) || self.near.contains(&v)
    }

    pub fn does(&self, inst: Inst) -> Does {
        let dfg = &self.func.dfg;
        match dfg.insts[inst] {
            InstructionData::Store { opcode, args: [v, base], offset, .. } => {
                let base = dfg.resolve_aliases(base);
                if self.near.contains(&base) {
                    return Does::Runs;
                }
                if !self.is.contains(&base) {
                    return Does::Nothing;
                }
                let v = dfg.resolve_aliases(v);
                match dfg.value_type(v) {
                    I64 | F64 if opcode == Opcode::Store => Does::Writes(offset.into(), v),
                    I64X2 => match dfg.value_def(v).inst().map(|made| dfg.insts[made]) {
                        Some(InstructionData::Unary { opcode: Opcode::Splat, arg }) => Does::Fills(offset.into(), Ok(dfg.resolve_aliases(arg))),
                        Some(InstructionData::UnaryConst { opcode: Opcode::Vconst, constant_handle }) => match dfg.constants.get(constant_handle).as_slice().as_chunks() {
                            (&[one, other], []) if one == other => Does::Fills(offset.into(), Err(u64::from_le_bytes(one))),
                            _ => Does::Runs,
                        },
                        _ => Does::Runs,
                    },
                    _ => Does::Runs,
                }
            }
            InstructionData::Load { opcode: Opcode::Load, arg, offset, .. } if self.is.contains(&dfg.resolve_aliases(arg)) => match dfg.value_type(dfg.first_result(inst)) {
                ty @ (I64 | F64) => Does::Reads(offset.into(), ty),
                _ => Does::Nothing,
            },
            data if data.opcode().is_call() || data.opcode().can_store() => Does::Runs,
            _ => Does::Nothing,
        }
    }

    /// If `inst` sets the pinned register: whether that is the window again. It is moved on for a call inside, and back after that.
    pub fn owns(&self, inst: Inst) -> Option<bool> {
        let dfg = &self.func.dfg;
        let InstructionData::Unary { opcode: Opcode::SetPinnedReg, arg } = dfg.insts[inst] else { return None };
        let by = dfg.value_def(dfg.resolve_aliases(arg)).inst().map(|made| dfg.insts[made]);
        let Some(InstructionData::Binary { opcode: Opcode::Iadd, args: [_, by] }) = by else { return Some(false) };
        let by = dfg.value_def(dfg.resolve_aliases(by)).inst().map(|made| dfg.insts[made]);
        Some(matches!(by, Some(InstructionData::UnaryImm { opcode: Opcode::Iconst, imm }) if imm.bits() < 0))
    }

    /// The words that are read only to be written elsewhere, or taken as numbers.
    fn copied(&self, order: &[Block]) -> HashSet<Value> {
        let dfg = &self.func.dfg;
        let insts = || order.iter().flat_map(|&block| self.func.layout.block_insts(block));
        let mut copied: HashSet<Value> = insts().filter(|&inst| matches!(self.does(inst), Does::Reads(_, I64))).map(|inst| dfg.first_result(inst)).collect();
        for inst in insts() {
            match dfg.insts[inst] {
                InstructionData::Store { args: [_, base], .. } => drop(copied.remove(&dfg.resolve_aliases(base))),
                InstructionData::LoadNoOffset { opcode: Opcode::Bitcast, .. } => {}
                _ => dfg.inst_values(inst).for_each(|v| drop(copied.remove(&dfg.resolve_aliases(v)))),
            }
        }
        copied
    }

    fn parts(&self, cfg: &ControlFlowGraph, order: &[Block]) -> Vec<Part> {
        let copied = self.copied(order);
        let number: HashMap<Block, usize> = order.iter().copied().zip(0..).collect();
        let none = vec![0; self.places.len().div_ceil(64)];
        let all = vec![u64::MAX; none.len()];
        let part = |&block: &Block| {
            let before = cfg.pred_iter(block).filter_map(|pred| number.get(&pred.block).copied()).collect();
            let after = cfg.succ_iter(block).filter_map(|to| number.get(&to).copied()).collect();
            let mut part = Part { block, cold: self.func.layout.is_cold(block), before, after, own: true, wants: none.clone(), floats: none.clone(), words: none.clone(), leaves: none.clone(), keeps: all.clone(), known: none.clone() };
            for inst in self.func.layout.block_insts(block) {
                if let Some(own) = self.owns(inst) {
                    part.own = own;
                }
                let mut there = |at: i32, reads: Option<Type>| {
                    let Some(&r) = self.slots.get(&at) else { return };
                    if let Some(ty) = reads
                        && has(&part.keeps, r)
                        && !has(&part.leaves, r)
                    {
                        add(&mut part.wants, r);
                        if ty == F64 {
                            add(&mut part.floats, r);
                        } else if !copied.contains(&self.func.dfg.first_result(inst)) {
                            add(&mut part.words, r);
                        }
                    }
                    add(&mut part.leaves, r);
                    if reads.is_none() {
                        part.keeps[r / 64] &= !(1 << (r % 64));
                    }
                };
                match self.does(inst) {
                    Does::Nothing => {}
                    Does::Writes(at, _) => there(at, None),
                    Does::Fills(at, _) => {
                        there(at, None);
                        there(at + 8, None);
                    }
                    Does::Reads(at, ty) => there(at, Some(ty)),
                    Does::Runs => {
                        part.leaves.fill(0);
                        part.keeps.fill(0);
                    }
                }
            }
            part
        };
        let mut parts: Vec<Part> = order.iter().map(part).collect();
        for i in 0..parts.len() {
            if !self.func.layout.block_insts(parts[i].block).any(|inst| self.owns(inst).is_some()) {
                parts[i].own = parts[i].before.iter().all(|&from| from >= i || parts[from].own);
            }
        }
        parts
    }

    /// Finds what may be read after the start of each block before it is written, or lost.
    fn want(&self, parts: &mut [Part]) {
        let mut more = true;
        while more {
            more = false;
            for i in (0..parts.len()).rev() {
                for w in 0..parts[i].wants.len() {
                    let sets = |part: &Part| [part.wants[w], part.floats[w], part.words[w]];
                    let mut now = [0; 3];
                    for &to in &parts[i].after {
                        now.iter_mut().zip(sets(&parts[to])).for_each(|(now, there)| *now |= there);
                    }
                    let before = sets(&parts[i]);
                    now.iter_mut().zip(before).for_each(|(now, own)| *now = own | *now & parts[i].keeps[w]);
                    more |= now != before;
                    [parts[i].wants[w], parts[i].floats[w], parts[i].words[w]] = now;
                }
            }
        }
    }

    /// Finds what is to be known at the start of each block: what all that come there know, but for some that can read it on the way.
    fn know(&self, parts: &mut [Part]) {
        for i in 1..parts.len() {
            parts[i].known = parts[i].wants.clone();
        }
        let mut more = true;
        while more {
            more = false;
            for i in 1..parts.len() {
                for w in 0..parts[i].known.len() {
                    let at_end = |from: usize| parts[from].leaves[w] | parts[from].known[w] & parts[from].keeps[w];
                    let (mut any, mut each) = (0, u64::MAX);
                    let (mut backs, mut back) = (false, u64::MAX);
                    for &from in &parts[i].before {
                        let there = at_end(from);
                        // Where it cannot be read on the way, it has to be known.
                        let reads = parts[from].own && !parts[i].cold && parts[i].before.len() > 1;
                        if parts[from].cold && reads {
                            continue;
                        }
                        any |= there;
                        each &= there;
                        if from >= i || !reads {
                            back &= there;
                        }
                        backs |= from >= i;
                    }
                    // A loop that keeps it is worth reading it once before.
                    let known = parts[i].known[w] & any & if backs { back } else { each };
                    more |= known != parts[i].known[w];
                    parts[i].known[w] = known;
                }
            }
        }
    }

    /// Goes through all blocks with what is known then, and gives the rest on the ways to them.
    fn give(self, parts: &[Part]) {
        let mut params: Vec<HashMap<usize, Value>> = Vec::with_capacity(parts.len());
        let mut window = self;
        for part in parts {
            let mut here = HashMap::new();
            if part.before.len() > 1 {
                for r in (0..window.places.len()).filter(|&r| has(&part.known, r)) {
                    here.insert(r, window.func.dfg.append_block_param(part.block, if has(&window.numbers, r) && (has(&part.floats, r) || !has(&part.words, r)) { F64 } else { I64 }));
                }
            }
            params.push(here);
        }
        let mut ends: Vec<HashMap<usize, Value>> = Vec::with_capacity(parts.len());
        for (i, part) in parts.iter().enumerate() {
            let mut now = match part.before[..] {
                // It comes before this one, as there is no other way here.
                [from] if from < i => ends[from].iter().filter(|&(&r, _)| has(&part.known, r)).map(|(&r, &v)| (r, v)).collect(),
                _ => params[i].clone(),
            };
            window.go(part.block, &mut now);
            ends.push(now);
        }
        for (i, part) in parts.iter().enumerate() {
            window.pass(part, &ends[i], parts, &params);
        }
    }

    /// Goes through `block` with the values that are known.
    fn go(&mut self, block: Block, now: &mut HashMap<usize, Value>) {
        let mut next = self.func.layout.first_inst(block);
        while let Some(inst) = next {
            next = self.func.layout.next_inst(inst);
            match self.does(inst) {
                Does::Nothing => {}
                Does::Writes(at, v) => {
                    if let Some(&r) = self.slots.get(&at) {
                        now.insert(r, v);
                    }
                }
                Does::Fills(at, v) => {
                    let v = v.unwrap_or_else(|bits| FuncCursor::new(self.func).at_inst(inst).ins().iconst(I64, bits.cast_signed()));
                    for at in [at, at + 8] {
                        if let Some(&r) = self.slots.get(&at) {
                            now.insert(r, v);
                        }
                    }
                }
                Does::Reads(at, ty) => {
                    let (r, read) = (self.slots[&at], self.func.dfg.first_result(inst));
                    if let Some(&v) = now.get(&r) {
                        let v = self.typed(inst, v, ty);
                        self.func.dfg.clear_results(inst);
                        self.func.dfg.change_to_alias(read, v);
                        self.func.layout.remove_inst(inst);
                    } else {
                        now.insert(r, read);
                    }
                }
                Does::Runs => now.clear(),
            }
        }
    }

    /// The value as one of this type, before `inst`.
    pub fn typed(&mut self, inst: Inst, v: Value, ty: Type) -> Value {
        if self.func.dfg.value_type(v) == ty {
            return v;
        }
        let mut at = FuncCursor::new(self.func).at_inst(inst);
        at.use_srcloc(inst);
        at.ins().bitcast(ty, MemFlagsData::new(), v)
    }

    /// Gives the blocks after `part` what they are to know, by what is known at its end.
    fn pass(&mut self, part: &Part, now: &HashMap<usize, Value>, parts: &[Part], params: &[HashMap<usize, Value>]) {
        let Some(last) = self.func.layout.last_inst(part.block) else { return };
        let dfg = &self.func.dfg;
        let calls: Vec<Block> = dfg.insts[last].branch_destination(&dfg.jump_tables, &dfg.exception_tables).iter().map(|call| call.block(&dfg.value_lists)).collect();
        let single = calls.len() == 1;
        for (n, to) in calls.into_iter().enumerate() {
            let Some(&i) = part.after.iter().find(|&&i| parts[i].block == to) else { continue };
            if params[i].is_empty() {
                continue;
            }
            // In the order that they were made in.
            let wants: Vec<(usize, Type)> = (0..self.places.len()).filter_map(|r| Some((r, self.func.dfg.value_type(*params[i].get(&r)?)))).collect();
            let mut before = last;
            if !single && wants.iter().any(|(r, ty)| now.get(r).is_none_or(|&v| self.func.dfg.value_type(v) != *ty)) {
                before = self.between(part.block, last, n, to);
            }
            let given: Vec<BlockArg> = wants
                .into_iter()
                .map(|(r, ty)| {
                    BlockArg::Value(match now.get(&r) {
                        Some(&v) => self.typed(before, v, ty),
                        None => self.read(before, r, ty),
                    })
                })
                .collect();
            let n = if before == last { n } else { 0 };
            let dfg = &mut self.func.dfg;
            dfg.insts[before].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)[n].extend(given, &mut dfg.value_lists);
        }
    }

    /// Reads register `r` before `inst`.
    fn read(&mut self, inst: Inst, r: usize, ty: Type) -> Value {
        let at = self.places[r];
        let mut to = FuncCursor::new(self.func).at_inst(inst);
        to.use_srcloc(inst);
        let window = to.ins().get_pinned_reg(I64);
        to.ins().load(ty, MemFlagsData::trusted(), window, at)
    }

    /// Makes a block on way `n` of `last`, which goes to `to`, and gives the jump at its end.
    pub fn between(&mut self, block: Block, last: Inst, n: usize, to: Block) -> Inst {
        let between = self.func.dfg.make_block();
        self.func.layout.insert_block_after(between, block);
        if self.func.layout.is_cold(to) || self.func.layout.is_cold(block) {
            self.func.layout.set_cold(between);
        }
        let dfg = &mut self.func.dfg;
        let call = &mut dfg.insts[last].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)[n];
        let given: Vec<BlockArg> = call.args(&dfg.value_lists).collect();
        call.clear(&mut dfg.value_lists);
        call.set_block(between, &mut dfg.value_lists);
        let mut at = FuncCursor::new(self.func).at_bottom(between);
        at.use_srcloc(last);
        at.ins().jump(to, &given)
    }
}
