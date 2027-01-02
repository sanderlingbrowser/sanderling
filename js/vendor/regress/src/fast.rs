//! A matcher for texts of single units, bytes that are all ASCII or 16-bit units that each count as a character. It does what the general one does, but
//! knows beforehand with which units each way on can begin: where only one way can, there is nothing to go back to, and nothing is kept.

use crate::api::{Halt, Regex};
use crate::codepointset::CodePointSet;
use crate::insn::{CompiledRegex, Insn};
use crate::start::Start;
pub use crate::start::Unit;
use crate::tried::Tried;
use crate::unicode;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};
use core::ops::Range;

/// No place, for a group.
const NONE: u32 = u32::MAX;

/// After how many steps the watcher is asked, and the memory looked at.
const STEPS: u32 = 4096;

/// At most this many places to go back to: some 40 MB.
const MOST_BACKS: usize = 2_500_000;

/// After this many steps, and [`MORE_STEPS`] for each unit of the text, a search notes what it has tried.
const MANY_STEPS: u64 = 1 << 16;
const MORE_STEPS: u64 = 8;

/// Programs longer than this are left to the general matcher.
const LONGEST: usize = 1 << 14;

/// About how many of a thousand units in the texts of pages are each ASCII one, and are another.
const OFTEN: [u8; 129] = {
    let mut of = [1; 129];
    let mut u = 0;
    while u < 0x80 {
        of[u] = match u as u8 {
            b' ' => 150,
            b'a' | b'e' | b'i' | b'n' | b'o' | b'r' | b's' | b't' => 55,
            b'a'..=b'z' => 18,
            b'0'..=b'9' | b'\n' | b'.' | b',' | b'-' | b'"' | b'/' | b'=' => 8,
            b'A'..=b'Z' | b'_' | b'<' | b'>' | b'(' | b')' | b':' | b';' | b'\'' => 4,
            _ => 1,
        };
        u += 1;
    }
    of[Next::OTHER] = 30;
    of
};

/// What may come next: ASCII units by bit, then whether any other may, then whether the end of the text may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Next([u64; 3]);

impl Next {
    const OTHER: usize = 128;
    const END: usize = 129;
    const ANY: Self = Self([u64::MAX, u64::MAX, 3]);
    const AT_END: Self = Self([0, 0, 2]);

    #[inline(always)]
    fn place<U: Unit>(unit: Option<U>) -> usize {
        unit.map_or(Self::END, |u| (u.into() as usize).min(Self::OTHER))
    }

    #[inline(always)]
    fn has(&self, place: usize) -> bool {
        self.0[place >> 6] >> (place & 63) & 1 != 0
    }

    fn add(&mut self, unit: u32) {
        let place = (unit as usize).min(Self::OTHER);
        self.0[place >> 6] |= 1 << (place & 63);
    }

    fn or(self, other: Self) -> Self {
        Self([self.0[0] | other.0[0], self.0[1] | other.0[1], self.0[2] | other.0[2]])
    }

    /// The sum of [`OFTEN`] for those in it.
    fn often(&self) -> u32 {
        self.places().map(|place| OFTEN.get(place).copied().unwrap_or(0)).map(u32::from).sum()
    }

    /// The places in it, from the first on.
    fn places(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(i, &word)| core::iter::successors(Some(word), |w| Some(w & w.wrapping_sub(1))).take_while(|&w| w != 0).map(move |w| i * 64 + w.trailing_zeros() as usize))
    }

    fn meets(self, other: Self) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }
}

/// Which of the units past ASCII are in a class.
#[derive(Debug, Clone)]
enum Other {
    No,
    All,
    /// All but the two that end lines.
    InLine,
    In(CodePointSet),
    NotIn(CodePointSet),
}

#[derive(Debug, Clone)]
struct Class {
    next: Next,
    other: Other,
}

impl Class {
    fn all() -> Self {
        Self { next: Next([u64::MAX, u64::MAX, 1]), other: Other::All }
    }

    fn of(units: &[u32]) -> Self {
        let mut next = Next::default();
        units.iter().for_each(|&u| next.add(u));
        let mut past = CodePointSet::new();
        units.iter().filter(|&&u| u >= 0x80).for_each(|&u| past.add_one(u));
        Self { next, other: if past.is_empty() { Other::No } else { Other::In(past) } }
    }

    fn of_points(points: &CodePointSet, invert: bool) -> Self {
        let mut next = Next::default();
        for i in points.intervals() {
            (i.first..=i.last.min(0x80)).for_each(|u| next.add(u));
            if i.last >= 0x80 {
                next.add(0x80);
            }
        }
        if invert {
            // Whether it leaves out all others is of no matter: the class is asked.
            next = Next([!next.0[0], !next.0[1], 1]);
            Self { next, other: Other::NotIn(points.clone()) }
        } else {
            let other = if next.has(Next::OTHER) { Other::In(points.clone()) } else { Other::No };
            Self { next, other }
        }
    }

    #[inline(always)]
    fn has<U: Unit>(&self, unit: U) -> bool {
        let u: u32 = unit.into();
        if u < 0x80 { self.next.has(u as usize) } else { self.has_other(u) }
    }

    fn has_other(&self, u: u32) -> bool {
        match &self.other {
            Other::No => false,
            Other::All => true,
            Other::InLine => !matches!(u, 0x2028 | 0x2029),
            Other::In(points) => points.contains(u),
            Other::NotIn(points) => !points.contains(u),
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Goal,
    Fail,
    Char(u32),
    /// These of the program's texts.
    Text(Range<u32>),
    One(u32),
    StartOfLine { multiline: bool },
    EndOfLine { multiline: bool },
    WordBoundary { invert: bool, unicode: bool },
    Jump(u32),
    /// First the way `a`, then `b`.
    Alt { a: u32, b: u32, first_a: Next, first_b: Next },
    /// As many of a class as there are, at most `max`; then as few as needed fewer. `sure`: fewer are of no use.
    Many { class: u32, min: u32, max: u32, sure: bool, after: Next },
    /// As few of a class as needed.
    Few { class: u32, min: u32, max: u32, after: Next },
    Loop { id: u32, min: u32, max: u32, greedy: bool, exit: u32, first: Next, after: Next },
    Again(u32),
    Open(u32),
    Close(u32),
    Reset(u32),
    BackRef { group: u32, icase: bool },
    Look { behind: bool, negate: bool, groups: Range<u32>, on: u32 },
}

#[derive(Debug, Clone, Copy)]
enum Back {
    /// Go on at `at` with the place `pos`.
    Go { at: u32, pos: u32 },
    /// The same, with ever fewer units, down to `min`. The op before `at` says what must follow.
    Fewer { at: u32, min: u32, pos: u32 },
    /// The same with ever more, `left` at most.
    More { at: u32, pos: u32, left: u32 },
    Group { id: u32, start: u32, end: u32 },
    Count { id: u32, rounds: u32, from: u32 },
    /// One more round of the loop at `at`.
    Round { at: u32, pos: u32, rounds: u32 },
}

/// What a search needs beside the program; to be kept for the next one.
#[derive(Debug, Default)]
pub struct Room {
    back: Vec<Back>,
    groups: Vec<[u32; 2]>,
    loops: Vec<[u32; 2]>,
    /// Without a limit: how many steps there were when their count last began anew.
    spent: u64,
    /// Not in [`Run`], which is asked at each step: larger, that took up to 12 % longer.
    tried: Option<Box<Tried>>,
}

impl Room {
    /// What the groups of the match found last hold.
    pub fn groups(&self) -> impl ExactSizeIterator<Item = Option<Range<usize>>> + '_ {
        self.groups.iter().map(|&[start, end]| (start != NONE && end != NONE).then(|| start as usize..end as usize))
    }

    /// Gives back what a large search took.
    pub fn shrink(&mut self) {
        const KEPT: usize = 1 << 12;
        if self.back.capacity() > KEPT {
            self.back = Vec::new();
        }
    }
}

/// How a search ends that finds nothing certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    Halt(Halt),
    /// It took more steps than allowed.
    Steps,
}

/// Where a match can begin: what its first units can be, one after the other.
#[derive(Debug)]
struct Window {
    /// It says nothing of a match that begins the text, as the pattern asks for that somewhere.
    later: bool,
    /// A match has at least as many units, and each of these there.
    sets: Vec<Next>,
    /// Which of them is looked for: the one that is the least common.
    rare: usize,
    /// Its units, if they are few: the last one is repeated.
    few: Option<[u8; 3]>,
    /// What can come at such a place, if a match may be empty.
    next: Next,
}

impl Window {
    const LONGEST: usize = 8;

    fn new(sets: Vec<Next>, next: Next, later: bool) -> Self {
        let few = |set: &Next| {
            if set.0[2] != 0 || set.0[0].count_ones() + set.0[1].count_ones() > 3 {
                return None;
            }
            let mut units = set.places().map(|u| u as u8);
            let first = units.next()?;
            let second = units.next().unwrap_or(first);
            Some([first, second, units.next().unwrap_or(second)])
        };
        // Looking for few units goes many at a time, but each one found takes a while.
        let cost = |set: &Next| (if few(set).is_some() { 1 } else { 10 }) * 100 + 8 * set.often();
        let rare = (0..sets.len()).min_by_key(|&i| cost(&sets[i])).unwrap_or(0);
        let few = sets.get(rare).and_then(few);
        Self { later, sets, rare, few, next }
    }

    /// The first place from `at` on where a match may begin, if there is one.
    fn find<U: Unit>(&self, units: &[U], mut at: usize) -> Option<usize> {
        if at == 0 && self.later {
            return Some(at);
        }
        if self.sets.is_empty() {
            if self.next != Next::ANY {
                at += units.get(at..)?.iter().position(|&u| self.next.has(Next::place(Some(u)))).unwrap_or(units.len() - at);
            }
            return (at < units.len() || self.next.has(Next::END)).then_some(at);
        }
        let set = &self.sets[self.rare];
        // The end of where the rare one can be.
        let end = units.len().checked_sub(self.sets.len())? + self.rare + 1;
        loop {
            let rest = units.get(at + self.rare..end)?;
            at += match self.few {
                Some([a, b, _]) if a == b => U::find(rest, a),
                Some(few) => U::find_few(rest, few),
                None => rest.iter().position(|&u| set.has(Next::place(Some(u)))),
            }?;
            if self.sets.iter().zip(&units[at..]).all(|(set, &u)| set.has(Next::place(Some(u)))) {
                return Some(at);
            }
            at += 1;
        }
    }
}

/// Where the ASCII `needle` is first in `text`.
pub fn find_text(text: &[u8], needle: &[u8]) -> Option<usize> {
    /// Longer ones could take long, if they are nearly there at many places.
    const SHORT: usize = 32;
    match needle {
        [] => Some(0),
        &[unit] => memchr::memchr(unit, text),
        _ if needle.len() > SHORT => memchr::memmem::find(text, needle),
        _ => {
            let (rare, &unit) = needle.iter().enumerate().min_by_key(|&(_, &u)| OFTEN.get(usize::from(u)))?;
            let mut at = 0;
            let end = text.len().checked_sub(needle.len())? + rare + 1;
            loop {
                at += memchr::memchr(unit, text.get(at + rare..end)?)?;
                if text[at..at + needle.len()] == *needle {
                    return Some(at);
                }
                at += 1;
            }
        }
    }
}

/// The program of a pattern.
#[derive(Debug)]
pub struct Fast {
    ops: Vec<Op>,
    classes: Vec<Class>,
    text: Vec<u32>,
    start: Start,
    window: Window,
    groups: usize,
    span_groups: usize,
    loops: usize,
    unicode: bool,
}

impl Fast {
    /// The program of `re`; none if that is very long.
    pub fn new(re: &Regex) -> Option<Self> {
        Maker::new(re.compiled()).make()
    }

    /// Where a search can go more than one way.
    fn parts(op: &Op) -> bool {
        matches!(op, Op::Alt { .. } | Op::Many { .. } | Op::Few { .. } | Op::Loop { .. } | Op::Again(_) | Op::Look { .. })
    }

    /// Notes for a search in `units` units. What a place in the program and in the text leads to depends on the loops around it too, and on what the
    /// groups hold if one is matched again later.
    fn tried(&self, units: usize) -> Tried {
        let mut asks = vec![false; self.ops.len() + 1];
        loop {
            let mut same = true;
            for (at, op) in self.ops.iter().enumerate().rev() {
                let asked = match op {
                    Op::Goal | Op::Fail => false,
                    Op::BackRef { .. } => true,
                    &Op::Jump(to) => asks[to as usize],
                    &Op::Alt { a, b, .. } => asks[a as usize] || asks[b as usize],
                    &Op::Loop { exit: to, .. } | &Op::Look { on: to, .. } => asks[at + 1] || asks[to as usize],
                    &Op::Again(begin) => asks[begin as usize + 1] || asks[at + 1],
                    _ => asks[at + 1],
                };
                same &= asked == asks[at];
                asks[at] = asked;
            }
            if same {
                break;
            }
        }
        let mut tried = Tried::new(units, self.ops.iter().filter_map(|op| if let &Op::BackRef { group, .. } = op { Some(group) } else { None }));
        for (at, op) in self.ops.iter().enumerate() {
            tried.place(at, Self::parts(op), asks[at]);
            match *op {
                Op::Loop { id, min, max, exit, .. } => tried.enter_loop(id, min, max, exit as usize),
                Op::Look { on, .. } => tried.enter_look(on as usize),
                _ => {}
            }
        }
        tried
    }

    /// The first match from the unit `start` on, or if `here` only one that begins there. The groups are in `room` then. `steps`: how many it may take, if there is a limit.
    pub fn find<U: Unit>(&self, units: &[U], start: usize, here: bool, room: &mut Room, steps: Option<u32>, watch: &dyn Fn() -> bool) -> Result<Option<Range<usize>>, Left> {
        self.search::<U, false>(units, start, here, room, self.groups, steps, watch)
    }

    /// As [`Self::find`] when only the range will be read, without recording unused groups when possible.
    pub fn find_span<U: Unit>(&self, units: &[U], start: usize, here: bool, room: &mut Room, steps: Option<u32>, watch: &dyn Fn() -> bool) -> Result<Option<Range<usize>>, Left> {
        self.search::<U, false>(units, start, here, room, self.span_groups, steps, watch)
    }

    /// As [`Self::find`], but no way is tried twice.
    #[cold]
    #[inline(never)]
    fn noted<U: Unit>(&self, units: &[U], start: usize, here: bool, room: &mut Room, groups: usize, watch: &dyn Fn() -> bool) -> Result<Option<Range<usize>>, Left> {
        room.tried = Some(Box::new(self.tried(units.len())));
        let found = self.search::<U, true>(units, start, here, room, groups, None, watch);
        room.tried = None;
        found
    }

    /// What takes long without a limit is searched on with notes.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn search<U: Unit, const NOTES: bool>(
        &self, units: &[U], start: usize, here: bool, room: &mut Room, groups: usize, steps: Option<u32>, watch: &dyn Fn() -> bool,
    ) -> Result<Option<Range<usize>>, Left> {
        if start > units.len() || here && self.start.anchored && start != 0 {
            return Ok(None);
        }
        let next = |at| if self.start.line { self.start.find(units, at) } else { self.window.find(units, at) };
        let Some(mut at) = (if here { Some(start) } else { next(start) }) else { return Ok(None) };
        room.spent = 0;
        room.back.clear();
        room.groups.clear();
        room.groups.resize(groups, [NONE; 2]);
        room.loops.clear();
        room.loops.resize(self.loops, [0; 2]);
        let mut run = Run { fast: self, units, room, steps: 0, most: steps.unwrap_or(u32::MAX), next: steps.unwrap_or(STEPS).min(STEPS), left: None, watch };
        let left = loop {
            if let Some(end) = run.run::<true, NOTES>(0, at) {
                return Ok(Some(at..end));
            }
            if let Some(left) = run.left {
                break left;
            }
            if here || self.start.anchored || at >= units.len() {
                return Ok(None);
            }
            let Some(more) = next(at + 1) else { return Ok(None) };
            at = more;
            run.room.groups.fill([NONE; 2]);
            if run.tick() {
                break run.left.unwrap_or(Left::Steps);
            }
        };
        if !NOTES && steps.is_none() && left == Left::Steps { self.noted(units, at, here, room, groups, watch) } else { Err(left) }
    }
}

struct Run<'a, U> {
    fast: &'a Fast,
    units: &'a [U],
    room: &'a mut Room,
    steps: u32,
    /// After which the search is given up.
    most: u32,
    /// When to look up next.
    next: u32,
    left: Option<Left>,
    watch: &'a dyn Fn() -> bool,
}

impl<U: Unit> Run<'_, U> {
    /// Counts a step. Whether to give up.
    #[inline(always)]
    fn tick(&mut self) -> bool {
        self.steps += 1;
        self.steps >= self.next && self.look_up()
    }

    #[cold]
    fn look_up(&mut self) -> bool {
        if self.left.is_none() {
            if self.steps >= self.most {
                self.left = Some(Left::Steps);
            } else if self.room.back.len() > MOST_BACKS {
                self.left = Some(Left::Halt(Halt::TooLong));
            } else if (self.watch)() {
                self.left = Some(Left::Halt(Halt::Stopped));
            } else if self.most == u32::MAX && self.room.tried.is_none() && self.room.spent > MANY_STEPS + MORE_STEPS * self.units.len() as u64 {
                self.left = Some(Left::Steps);
            } else {
                // With a limit the count goes on until then.
                if self.most == u32::MAX {
                    self.room.spent += u64::from(self.steps);
                    self.steps = 0;
                }
                self.next = (self.steps + STEPS).min(self.most);
            }
        }
        self.left.is_some()
    }

    #[inline(always)]
    fn unit<const FORWARD: bool>(&self, pos: usize) -> Option<U> {
        if FORWARD { self.units.get(pos).copied() } else { self.units.get(pos.wrapping_sub(1)).copied() }
    }

    #[inline(always)]
    fn step<const FORWARD: bool>(pos: usize, n: usize) -> usize {
        if FORWARD { pos + n } else { pos - n }
    }

    fn ends_line(unit: Option<U>, multiline: bool) -> bool {
        unit.is_none_or(|u| multiline && matches!(u.into(), 0xA | 0xD | 0x2028 | 0x2029))
    }

    fn in_word(unit: Option<U>, unicode: bool) -> bool {
        unit.is_some_and(|u| {
            let u: u32 = u.into();
            match u8::try_from(u) {
                Ok(b) if b < 0x80 => b.is_ascii_alphanumeric() || b == b'_',
                _ => unicode && crate::unicodetables::nonascii_folds_to_ascii_word_char(u),
            }
        })
    }

    fn same(&self, a: U, b: U, icase: bool) -> bool {
        let (a, b): (u32, u32) = (a.into(), b.into());
        a == b || icase && unicode::fold_code_point(a, self.fast.unicode) == unicode::fold_code_point(b, self.fast.unicode)
    }

    /// Where `pos` is after what the group holds, if that is there once more.
    #[inline(always)]
    fn repeated<const FORWARD: bool>(&self, pos: usize, group: u32, icase: bool) -> Option<usize> {
        let [start, end] = self.room.groups[group as usize];
        if start == NONE || end == NONE {
            return Some(pos);
        }
        let held = &self.units[start as usize..end as usize];
        let here = if FORWARD { pos..pos + held.len() } else { pos.checked_sub(held.len())?..pos };
        let found = self.units.get(here)?;
        held.iter().zip(found).all(|(&a, &b)| self.same(a, b, icase)).then(|| Self::step::<FORWARD>(pos, held.len()))
    }

    /// How many units of `class` there are from `pos` on, at most `max`.
    #[inline(always)]
    fn count<const FORWARD: bool>(&self, class: &Class, pos: usize, max: usize) -> usize {
        if FORWARD {
            let rest = &self.units[pos..];
            let rest = &rest[..max.min(rest.len())];
            if matches!(class.other, Other::All) && class.next == Class::all().next {
                return rest.len();
            }
            rest.iter().position(|&u| !class.has(u)).unwrap_or(rest.len())
        } else {
            let rest = &self.units[..pos];
            let rest = &rest[rest.len() - max.min(rest.len())..];
            rest.iter().rev().position(|&u| !class.has(u)).unwrap_or(rest.len())
        }
    }

    /// Takes the way back that is nearest. None if there is none down to `base`, or matching is given up.
    #[inline(always)]
    fn back<const FORWARD: bool>(&mut self, base: usize) -> Option<(usize, usize)> {
        if self.left.is_some() || self.tick() {
            self.room.back.truncate(base);
            return None;
        }
        while self.room.back.len() > base {
            let last = self.room.back.last_mut()?;
            match *last {
                Back::Go { at, pos } => {
                    self.room.back.pop();
                    return Some((at as usize, pos as usize));
                }
                Back::Fewer { at, min, pos: from } => {
                    let Some(Op::Many { after, .. }) = self.fast.ops.get(at as usize - 1) else { unreachable!("only made there") };
                    let mut pos = from as usize;
                    let found = loop {
                        if pos == min as usize {
                            break false;
                        }
                        pos = if FORWARD { pos - 1 } else { pos + 1 };
                        let next = if FORWARD { self.units.get(pos) } else { self.units.get(pos.wrapping_sub(1)) };
                        if after.has(Next::place(next.copied())) {
                            break true;
                        }
                    };
                    self.steps = self.steps.saturating_add((pos.abs_diff(from as usize) >> 5) as u32);
                    if !found || pos == min as usize {
                        self.room.back.pop();
                    } else {
                        *last = Back::Fewer { at, min, pos: pos as u32 };
                    }
                    if found {
                        return Some((at as usize, pos));
                    }
                }
                Back::More { at, pos: from, left } => {
                    let Some(Op::Few { class, after, .. }) = self.fast.ops.get(at as usize - 1) else { unreachable!("only made there") };
                    let class = &self.fast.classes[*class as usize];
                    let (mut pos, mut left) = (from as usize, left);
                    let mut unit = if FORWARD { self.units.get(pos) } else { self.units.get(pos.wrapping_sub(1)) };
                    let found = loop {
                        if left == 0 || !unit.is_some_and(|&u| class.has(u)) {
                            break false;
                        }
                        pos = Self::step::<FORWARD>(pos, 1);
                        left -= u32::from(left != u32::MAX);
                        unit = if FORWARD { self.units.get(pos) } else { self.units.get(pos.wrapping_sub(1)) };
                        if after.has(Next::place(unit.copied())) {
                            break true;
                        }
                    };
                    self.steps = self.steps.saturating_add((pos.abs_diff(from as usize) >> 5) as u32);
                    if found {
                        *last = Back::More { at, pos: pos as u32, left };
                        return Some((at as usize, pos));
                    }
                    self.room.back.pop();
                }
                Back::Group { id, start, end } => {
                    self.room.groups[id as usize] = [start, end];
                    self.room.back.pop();
                }
                Back::Count { id, rounds, from } => {
                    self.room.loops[id as usize] = [rounds, from];
                    self.room.back.pop();
                }
                Back::Round { at, pos, rounds } => {
                    self.room.back.pop();
                    let Op::Loop { id, .. } = self.fast.ops[at as usize] else { unreachable!("only made there") };
                    // What is before this on the stack brings back what the loop had.
                    self.room.loops[id as usize] = [rounds + 1, pos];
                    return Some((at as usize + 1, pos as usize));
                }
            }
        }
        None
    }

    /// The next op of the loop at `at`, at the start or the end of a round.
    fn round(&mut self, at: usize, pos: usize, next: usize) -> Option<usize> {
        let &Op::Loop { id, min, max, greedy, exit, first, after } = &self.fast.ops[at] else { unreachable!("only asked of a loop") };
        let [rounds, from] = self.room.loops[id as usize];
        // A round that took nothing is not tried again once there were enough.
        if from as usize == pos && rounds > min {
            return None;
        }
        let here = pos as u32;
        let can = (rounds < max && first.has(next), rounds >= min && after.has(next));
        match can {
            (false, false) => return None,
            (false, true) => return Some(exit as usize),
            (true, false) => self.room.back.push(Back::Count { id, rounds, from }),
            (true, true) if greedy => {
                self.room.back.extend([Back::Go { at: exit, pos: here }, Back::Count { id, rounds, from }]);
            }
            (true, true) => {
                self.room.back.extend([Back::Count { id, rounds, from }, Back::Round { at: at as u32, pos: here, rounds }]);
                self.room.loops[id as usize] = [rounds, here];
                return Some(exit as usize);
            }
        }
        self.room.loops[id as usize] = [rounds + 1, here];
        Some(at + 1)
    }

    /// Whether what looks ahead or behind lets the match go on.
    fn look<const NOTES: bool>(&mut self, at: usize, pos: usize, behind: bool, negate: bool, groups: &Range<u32>) -> bool {
        let range = groups.start as usize..groups.end as usize;
        let saved = self.room.groups[range.clone()].to_vec();
        let base = self.room.back.len();
        let found = if behind { self.run::<false, NOTES>(at + 1, pos) } else { self.run::<true, NOTES>(at + 1, pos) }.is_some();
        if let (true, true, Some(tried)) = (NOTES, found, &mut self.room.tried) {
            tried.forget(at + 1);
        }
        self.room.back.truncate(base);
        if found && !negate {
            self.room.back.extend((groups.start..).zip(saved).map(|(id, [start, end])| Back::Group { id, start, end }));
        } else {
            self.room.groups[range].copy_from_slice(&saved);
        }
        self.left.is_none() && found != negate
    }

    /// Whether the op `at` was tried at `pos` before, in vain. Notes that it is now.
    fn again(&mut self, at: usize, pos: usize) -> bool {
        self.room.tried.as_mut().is_some_and(|tried| tried.again(at, pos, &self.room.loops, &self.room.groups))
    }

    /// Matches from the op `at` and the place `pos` on. If `NOTES`, no way is tried twice: a way that is met again did not lead to a match, or the search
    /// would be over; it cannot still be on its way either, as each round of a loop takes something or changes its count. Returns where the match ends. What it leaves on the stack is for the caller to take off.
    fn run<const FORWARD: bool, const NOTES: bool>(&mut self, mut at: usize, mut pos: usize) -> Option<usize> {
        let base = self.room.back.len();
        let fast = self.fast;
        loop {
            if NOTES && Fast::parts(&fast.ops[at]) && self.again(at, pos) {
                (at, pos) = self.back::<FORWARD>(base)?;
                continue;
            }
            // Whether to go on with the next op, at the place `pos`.
            let goes = match &fast.ops[at] {
                Op::Goal => return Some(pos),
                Op::Fail => false,
                &Op::Char(c) => {
                    let is = self.unit::<FORWARD>(pos).is_some_and(|u| u.into() == c);
                    if is {
                        pos = Self::step::<FORWARD>(pos, 1);
                    }
                    is
                }
                Op::Text(range) => {
                    let text = &fast.text[range.start as usize..range.end as usize];
                    let is = self.units.get(pos..pos + text.len()).is_some_and(|units| units.iter().zip(text).all(|(&u, &t)| u.into() == t));
                    pos += text.len();
                    is
                }
                &Op::One(class) => {
                    let is = self.unit::<FORWARD>(pos).is_some_and(|u| fast.classes[class as usize].has(u));
                    if is {
                        pos = Self::step::<FORWARD>(pos, 1);
                    }
                    is
                }
                &Op::StartOfLine { multiline } => Self::ends_line(self.unit::<false>(pos), multiline),
                &Op::EndOfLine { multiline } => Self::ends_line(self.unit::<true>(pos), multiline),
                &Op::WordBoundary { invert, unicode } => (Self::in_word(self.unit::<false>(pos), unicode) != Self::in_word(self.unit::<true>(pos), unicode)) != invert,
                &Op::Jump(to) => {
                    at = to as usize;
                    continue;
                }
                Op::Alt { a, b, first_a, first_b } => {
                    let next = Next::place(self.unit::<FORWARD>(pos));
                    match (first_a.has(next), first_b.has(next)) {
                        (true, second) => {
                            if self.tick() {
                                false
                            } else {
                                if second {
                                    self.room.back.push(Back::Go { at: *b, pos: pos as u32 });
                                }
                                at = *a as usize;
                                continue;
                            }
                        }
                        (false, true) => {
                            at = *b as usize;
                            continue;
                        }
                        (false, false) => false,
                    }
                }
                Op::Many { class, min, max, sure, after } => {
                    let class = &fast.classes[*class as usize];
                    let n = self.count::<FORWARD>(class, pos, *max as usize);
                    self.steps = self.steps.saturating_add((n >> 5) as u32);
                    if n < *min as usize {
                        false
                    } else {
                        let least = Self::step::<FORWARD>(pos, *min as usize);
                        pos = Self::step::<FORWARD>(pos, n);
                        let goes = after.has(Next::place(self.unit::<FORWARD>(pos)));
                        if pos != least && !sure {
                            self.room.back.push(Back::Fewer { at: at as u32 + 1, min: least as u32, pos: pos as u32 });
                        }
                        goes
                    }
                }
                Op::Few { class, min, max, after } => {
                    let (min, max) = (*min as usize, *max);
                    if self.count::<FORWARD>(&fast.classes[*class as usize], pos, min) < min {
                        false
                    } else {
                        pos = Self::step::<FORWARD>(pos, min);
                        let left = if max == u32::MAX { max } else { max - min as u32 };
                        if left > 0 {
                            self.room.back.push(Back::More { at: at as u32 + 1, pos: pos as u32, left });
                        }
                        after.has(Next::place(self.unit::<FORWARD>(pos)))
                    }
                }
                &Op::Loop { id, .. } => {
                    let [rounds, from] = self.room.loops[id as usize];
                    self.room.back.push(Back::Count { id, rounds, from });
                    self.room.loops[id as usize] = [0, from];
                    let next = Next::place(self.unit::<FORWARD>(pos));
                    if let Some(to) = self.round(at, pos, next) {
                        at = to;
                        continue;
                    }
                    false
                }
                &Op::Again(begin) => {
                    let next = Next::place(self.unit::<FORWARD>(pos));
                    if !self.tick()
                        && let Some(to) = self.round(begin as usize, pos, next)
                    {
                        at = to;
                        continue;
                    }
                    false
                }
                &Op::Open(id) => {
                    if let Some(held) = self.room.groups.get_mut(id as usize) {
                        let [start, end] = *held;
                        *held = if FORWARD { [pos as u32, NONE] } else { [NONE, pos as u32] };
                        if self.room.back.len() > base {
                            self.room.back.push(Back::Group { id, start, end });
                        }
                    }
                    true
                }
                &Op::Close(id) => {
                    if let Some(held) = self.room.groups.get_mut(id as usize) {
                        held[usize::from(FORWARD)] = pos as u32;
                    }
                    true
                }
                &Op::Reset(id) => {
                    if let Some(held) = self.room.groups.get_mut(id as usize) && *held != [NONE; 2] {
                        let [start, end] = *held;
                        *held = [NONE; 2];
                        if self.room.back.len() > base {
                            self.room.back.push(Back::Group { id, start, end });
                        }
                    }
                    true
                }
                &Op::BackRef { group, icase } => match self.repeated::<FORWARD>(pos, group, icase) {
                    Some(to) => {
                        pos = to;
                        true
                    }
                    None => false,
                },
                Op::Look { behind, negate, groups, on } => {
                    if self.look::<NOTES>(at, pos, *behind, *negate, groups) {
                        at = *on as usize;
                        continue;
                    }
                    false
                }
            };
            if goes {
                at += 1;
            } else {
                (at, pos) = self.back::<FORWARD>(base)?;
            }
        }
    }
}

/// Makes a [`Fast`] of a compiled pattern.
struct Maker<'a> {
    re: &'a CompiledRegex,
    /// For each instruction, whether it is in what looks behind.
    behind: Vec<bool>,
    /// What each instruction can go on with.
    first: Vec<Next>,
    /// Whether that is asked for a match that does not begin the text.
    later: bool,
    /// The class of each instruction that takes one unit.
    class: Vec<u32>,
    classes: Vec<Class>,
}

impl<'a> Maker<'a> {
    fn new(re: &'a CompiledRegex) -> Self {
        Self { re, behind: Vec::new(), first: Vec::new(), later: false, class: Vec::new(), classes: Vec::new() }
    }

    fn class_of(&self, insn: &Insn) -> Option<Class> {
        Some(match insn {
            &Insn::Char(c) => Class::of(&[c]),
            Insn::CharSet(chars) => Class::of(chars),
            &Insn::Bracket(at) => {
                let bracket = self.re.brackets.get(at)?;
                Class::of_points(&bracket.cps, bracket.invert)
            }
            Insn::AsciiBracket(bits) => {
                let units: Vec<u32> = (0..0x80).filter(|&u| crate::bytesearch::ByteSet::contains(bits, u)).map(u32::from).collect();
                Class::of(&units)
            }
            Insn::MatchAny => Class::all(),
            Insn::MatchAnyExceptLineTerminator => {
                let mut class = Class::all();
                class.next.0[0] &= !(1 << 0xA | 1 << 0xD);
                class.other = Other::InLine;
                class
            }
            _ => return None,
        })
    }

    /// Whether the rounds of the loop from `begin` to its end all take something.
    fn takes(&self, begin: usize, end: usize) -> bool {
        let insns = &self.re.insns;
        let mut seen = vec![false; end + 1 - begin];
        let mut open = vec![begin + 1];
        while let Some(at) = open.pop() {
            if at == end {
                return false;
            }
            if at < begin || at > end || core::mem::replace(&mut seen[at - begin], true) {
                continue;
            }
            match &insns[at] {
                Insn::Goal | Insn::JustFail => {}
                &Insn::Jump { target } => open.push(target as usize),
                &Insn::Alt { secondary } => open.extend([at + 1, secondary as usize]),
                Insn::EnterLoop(fields) => open.extend([at + 1, fields.exit as usize]),
                &Insn::LoopAgain { .. } => open.push(at + 1),
                &Insn::Loop1CharBody { min_iters, .. } => open.extend((min_iters == 0).then_some(at + 2)),
                &Insn::Lookahead { continuation, .. } | &Insn::Lookbehind { continuation, .. } => open.push(continuation as usize),
                _ if self.class[at] != NONE => {}
                _ => open.push(at + 1),
            }
        }
        true
    }

    fn first_of(&self, at: usize) -> Next {
        let after = |to: usize| self.first.get(to).copied().unwrap_or(Next::ANY);
        match &self.re.insns[at] {
            Insn::Goal | Insn::BackRef { .. } => Next::ANY,
            Insn::JustFail => Next::default(),
            Insn::StartOfLine { multiline: false } if self.later && !self.behind[at] => Next::default(),
            // At the end nothing is taken after it.
            Insn::EndOfLine { multiline } if !self.behind[at] => {
                let mut next = Next::AT_END;
                if *multiline {
                    [0xA, 0xD, 0x80].into_iter().for_each(|u| next.add(u));
                }
                next
            }
            &Insn::Jump { target } => after(target as usize),
            &Insn::Alt { secondary } => after(at + 1).or(after(secondary as usize)),
            Insn::EnterLoop(fields) if fields.min_iters == 0 => after(at + 1).or(after(fields.exit as usize)),
            Insn::EnterLoop(_) => after(at + 1),
            &Insn::LoopAgain { begin } => after(begin as usize).or(after(at + 1)),
            &Insn::Loop1CharBody { min_iters, max_iters, .. } => {
                let one = if max_iters == 0 { Next::default() } else { after(at + 1) };
                if min_iters == 0 { one.or(after(at + 2)) } else { one }
            }
            &Insn::Lookahead { continuation, .. } | &Insn::Lookbehind { continuation, .. } => after(continuation as usize),
            _ => match self.classes.get(self.class[at] as usize) {
                Some(class) => class.next,
                None => after(at + 1),
            },
        }
    }

    /// Fills in `first`: the least that agrees with itself.
    fn firsts(&mut self) {
        const ROUNDS: usize = 16;
        self.first = vec![Next::default(); self.re.insns.len()];
        for _ in 0..ROUNDS {
            let mut same = true;
            for at in (0..self.first.len()).rev() {
                let next = self.first_of(at);
                same &= next == self.first[at];
                self.first[at] = next;
            }
            if same {
                return;
            }
        }
        self.first.fill(Next::ANY);
    }

    /// Where matches can begin, or only those that do not begin the text.
    fn window(&mut self) -> Window {
        const MOST: usize = 64;
        self.later = true;
        let known = if self.re.insns.iter().any(|insn| matches!(insn, Insn::StartOfLine { multiline: false })) { Some(core::mem::take(&mut self.first)) } else { None };
        let later = known.is_some();
        if later {
            self.firsts();
        }
        let next = self.first.first().copied().unwrap_or(Next::ANY);
        if let Some(known) = known {
            self.first = known;
        }
        let mut sets = Vec::new();
        // The instructions where a match can be, each with how many units its loop has taken.
        let mut places = vec![(0usize, 0usize)];
        while sets.len() < Window::LONGEST {
            let (mut set, mut after, mut ends) = (Next::default(), Vec::new(), false);
            let mut i = 0;
            while let Some(&(at, taken)) = places.get(i) {
                i += 1;
                let mut also = |to: (usize, usize), places: &mut Vec<_>| {
                    if !places.contains(&to) {
                        places.push(to);
                    }
                };
                match &self.re.insns[at] {
                    Insn::Goal | Insn::BackRef { .. } => ends = true,
                    Insn::EndOfLine { .. } => ends = true,
                    Insn::JustFail | Insn::StartOfLine { multiline: false } => {}
                    &Insn::Jump { target } => also((target as usize, 0), &mut places),
                    &Insn::Alt { secondary } => {
                        also((at + 1, 0), &mut places);
                        also((secondary as usize, 0), &mut places);
                    }
                    Insn::EnterLoop(fields) => {
                        also((at + 1, 0), &mut places);
                        if fields.min_iters == 0 {
                            also((fields.exit as usize, 0), &mut places);
                        }
                    }
                    &Insn::LoopAgain { begin } => {
                        also((begin as usize + 1, 0), &mut places);
                        also((at + 1, 0), &mut places);
                    }
                    &Insn::Loop1CharBody { min_iters, max_iters, .. } => {
                        if taken >= min_iters {
                            also((at + 2, 0), &mut places);
                        }
                        if taken < max_iters {
                            set = set.or(self.classes.get(self.class[at + 1] as usize).map_or(Next::ANY, |c| c.next));
                            after.push((at, (taken + 1).min(Window::LONGEST)));
                        }
                    }
                    &Insn::Lookahead { continuation, .. } | &Insn::Lookbehind { continuation, .. } => also((continuation as usize, 0), &mut places),
                    _ => match self.classes.get(self.class[at] as usize) {
                        Some(class) => {
                            set = set.or(class.next);
                            after.push((at + 1, 0));
                        }
                        None => also((at + 1, 0), &mut places),
                    },
                }
                if ends || places.len() > MOST {
                    return Window::new(sets, next, later);
                }
            }
            sets.push(set);
            after.sort_unstable();
            after.dedup();
            places = after;
        }
        Window::new(sets, next, later)
    }

    fn make(mut self) -> Option<Fast> {
        let insns = &self.re.insns;
        if insns.len() > LONGEST || usize::from(u16::MAX) < self.re.groups as usize {
            return None;
        }
        self.behind = vec![false; insns.len()];
        let mut entered = vec![false; insns.len() + 1];
        for (at, insn) in insns.iter().enumerate() {
            match insn {
                &Insn::Lookahead { continuation, .. } | &Insn::Lookbehind { continuation, .. } => {
                    // The inner ones come later.
                    let behind = matches!(insn, Insn::Lookbehind { .. });
                    self.behind[at + 1..continuation as usize].fill(behind);
                    entered[continuation as usize] = true;
                }
                &Insn::Jump { target } => entered[target as usize] = true,
                &Insn::Alt { secondary } => entered[secondary as usize] = true,
                Insn::EnterLoop(fields) => entered[fields.exit as usize] = true,
                _ => {}
            }
            let class = self.class_of(insn);
            self.class.push(if class.is_some() { self.classes.len() as u32 } else { NONE });
            self.classes.extend(class);
        }
        self.firsts();
        let window = self.window();
        let (mut ops, mut places, mut text) = (Vec::with_capacity(insns.len()), vec![0u32; insns.len() + 1], Vec::new());
        // Loops whose rounds all take something, and that need no count, are ways that part.
        let mut plain = vec![false; insns.len()];
        let mut at = 0;
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        while at < insns.len() {
            places[at] = ops.len() as u32;
            let mut taken = 1;
            ops.push(match &insns[at] {
                Insn::Goal => Op::Goal,
                Insn::JustFail => Op::Fail,
                &Insn::Char(c) => {
                    let run = insns[at..].iter().enumerate().take_while(|&(i, insn)| matches!(insn, Insn::Char(_)) && (i == 0 || !entered[at + i])).count();
                    if run > 1 && !self.behind[at] {
                        taken = run;
                        let from = text.len() as u32;
                        text.extend(insns[at..at + run].iter().map(|insn| if let &Insn::Char(c) = insn { c } else { NONE }));
                        Op::Text(from..text.len() as u32)
                    } else {
                        Op::Char(c)
                    }
                }
                &Insn::StartOfLine { multiline } => Op::StartOfLine { multiline },
                &Insn::EndOfLine { multiline } => Op::EndOfLine { multiline },
                &Insn::WordBoundary { invert } => Op::WordBoundary { invert, unicode: false },
                &Insn::WordBoundaryUnicodeICase { invert } => Op::WordBoundary { invert, unicode: true },
                &Insn::Jump { target } => Op::Jump(target),
                &Insn::Alt { secondary } => self.part(at + 1, secondary as usize),
                Insn::EnterLoop(fields) => {
                    let end = fields.exit as usize - 1;
                    plain[at] = fields.min_iters <= 1 && fields.max_iters == usize::MAX && self.takes(at, end);
                    match (plain[at], fields.min_iters, fields.greedy) {
                        (true, 0, true) => self.part(at + 1, end + 1),
                        (true, 0, false) => self.part(end + 1, at + 1),
                        (true, _, _) => Op::Jump(at as u32 + 1),
                        _ => Op::Loop {
                            id: fields.loop_id.into(),
                            min: count(fields.min_iters),
                            max: count(fields.max_iters),
                            greedy: fields.greedy,
                            exit: fields.exit,
                            first: self.first[at + 1],
                            after: self.first[end + 1],
                        },
                    }
                }
                &Insn::LoopAgain { begin } => {
                    let (body, exit) = (begin as usize + 1, at + 1);
                    let greedy = matches!(&insns[begin as usize], Insn::EnterLoop(fields) if fields.greedy);
                    match (plain[begin as usize], greedy) {
                        (true, true) => self.part(body, exit),
                        (true, false) => self.part(exit, body),
                        (false, _) => Op::Again(begin),
                    }
                }
                &Insn::Loop1CharBody { min_iters, max_iters, greedy } => {
                    taken = 2;
                    let class = self.class[at + 1];
                    let after = self.first[at + 2];
                    let (min, max) = (count(min_iters), count(max_iters));
                    if greedy {
                        Op::Many { class, min, max, sure: !self.classes.get(class as usize)?.next.meets(after), after }
                    } else {
                        Op::Few { class, min, max, after }
                    }
                }
                &Insn::BeginCaptureGroup(id) => Op::Open(id.into()),
                &Insn::EndCaptureGroup(id) => Op::Close(id.into()),
                &Insn::ResetCaptureGroup(id) => Op::Reset(id.into()),
                &Insn::BackRef { group, icase } => Op::BackRef { group, icase },
                &Insn::Lookahead { negate, start_group, end_group, continuation } => Op::Look { behind: false, negate, groups: start_group.into()..end_group.into(), on: continuation },
                &Insn::Lookbehind { negate, start_group, end_group, continuation } => Op::Look { behind: true, negate, groups: start_group.into()..end_group.into(), on: continuation },
                _ if self.class[at] != NONE => Op::One(self.class[at]),
                _ => return None,
            });
            at += taken;
        }
        places[insns.len()] = ops.len() as u32;
        for op in &mut ops {
            match op {
                Op::Jump(to) | Op::Again(to) | Op::Loop { exit: to, .. } | Op::Look { on: to, .. } => *to = places[*to as usize],
                Op::Alt { a, b, .. } => [a, b].into_iter().for_each(|to| *to = places[*to as usize]),
                _ => {}
            }
        }
        ops.shrink_to_fit();
        let groups = self.re.groups as usize;
        // In this subset no instruction reads a capture. Each branch advances and each compound loop can take its
        // body at most once. Each instruction can leave at most four undo records on one path, including the loop
        // count and its possible next round. Dropping group records cannot mask the backtracking stack limit.
        const _: () = assert!(4 * LONGEST < MOST_BACKS);
        let discard = groups != 0 && ops.iter().enumerate().all(|(at, op)| match op {
            Op::BackRef { .. } | Op::Look { .. } => false,
            Op::Loop { max, .. } => *max <= 1,
            Op::Jump(to) => *to as usize > at,
            Op::Alt { a, b, .. } => *a as usize > at && *b as usize > at,
            _ => true,
        });
        let span_groups = if discard { 0 } else { groups };
        Some(Fast { ops, classes: self.classes, text, start: self.re.start.clone(), window, groups, span_groups, loops: self.re.loops as usize, unicode: self.re.flags.unicode })
    }

    fn part(&self, a: usize, b: usize) -> Op {
        Op::Alt { a: a as u32, b: b as u32, first_a: self.first[a], first_b: self.first[b] }
    }
}

#[cfg(test)]
mod tests {
    use super::{Fast, Room};
    use crate::Regex;
    use std::string::String;

    type Found = Option<(core::ops::Range<usize>, Vec<Option<core::ops::Range<usize>>>)>;

    /// None if it takes too long.
    fn slow(re: &Regex, units: &[u16], from: usize) -> Option<Found> {
        let asked = core::cell::Cell::new(0);
        let much = || asked.replace(asked.get() + 1) > 4;
        Some(re.first_from_ucs2(units, from, &much).ok()?.map(|m| (m.range(), m.captures.clone())))
    }

    /// Compares both matchers at each place of `text`.
    fn check(pattern: &str, flags: &str, text: &str) {
        let Ok(re) = Regex::with_flags(pattern, flags) else { return };
        let fast = Fast::new(&re).expect("a short pattern");
        let (mut room, units) = (Room::default(), text.encode_utf16().collect::<Vec<_>>());
        for from in 0..=units.len() {
            let Some(expected) = slow(&re, &units, from) else { return };
            let found = fast.find(&units, from, false, &mut room, None, &|| false).expect("nobody stops it").map(|r| (r, room.groups().collect::<Vec<_>>()));
            assert_eq!(found, expected, "/{pattern}/{flags} in {text:?} from {from}");
            let here = fast.find(&units, from, true, &mut room, None, &|| false).expect("nobody stops it").map(|r| (r, room.groups().collect::<Vec<_>>()));
            assert_eq!(here, expected.clone().filter(|(r, _)| r.start == from), "/{pattern}/{flags} at {from} in {text:?}");
            for here in [false, true] {
                let noted = fast.noted(&units, from, here, &mut room, fast.groups, &|| false).expect("nobody stops it").map(|r| (r, room.groups().collect::<Vec<_>>()));
                assert_eq!(noted, expected.clone().filter(|(r, _)| !here || r.start == from), "/{pattern}/{flags} in {text:?} from {from} with notes");
            }
            if text.is_ascii() {
                let found = fast.find(text.as_bytes(), from, false, &mut room, None, &|| false).expect("nobody stops it").map(|r| (r, room.groups().collect::<Vec<_>>()));
                assert_eq!(found, expected, "/{pattern}/{flags} in the bytes {text:?} from {from}");
                let span = fast.find_span(text.as_bytes(), from, false, &mut room, None, &|| false).expect("nobody stops it");
                assert_eq!(span, expected.as_ref().map(|(r, _)| r.clone()), "/{pattern}/{flags} span in {text:?} from {from}");
            }
        }
    }

    struct Dice(u64);

    #[test]
    fn span_preserves_captures_when_referenced_and_obeys_the_same_limits() {
        for source in [r"(a)\1", "(?=(a))a", "(a+)+"] {
            let fast = Fast::new(&Regex::new(source).unwrap()).unwrap();
            assert_ne!(fast.span_groups, 0, "{source}");
        }
        let source = r"^\d{1,3}\.\d{1,3}\.\d{1,3}(-(preview|beta|rc)\.\d{1,3})?$";
        let fast = Fast::new(&Regex::new(source).unwrap()).unwrap();
        assert_eq!(fast.span_groups, 0);
        for text in ["0.1.0", "27.3.111-beta.3", "a.1.0", "0.1.0-rc."] {
            for limit in [None, Some(1), Some(2), Some(3), Some(16)] {
                let mut room = Room::default();
                let full = fast.find(text.as_bytes(), 0, true, &mut room, limit, &|| false);
                assert_eq!(full, fast.find_span(text.as_bytes(), 0, true, &mut room, limit, &|| false));
            }
        }
        let fast = Fast::new(&Regex::new("^(a+)(x|y)$").unwrap()).unwrap();
        assert_eq!(fast.span_groups, 0);
        let text = "a".repeat(200_000) + "z";
        let mut room = Room::default();
        let interrupted = fast.find(text.as_bytes(), 0, true, &mut room, None, &|| true);
        assert_eq!(interrupted, Err(super::Left::Halt(crate::Halt::Stopped)));
        assert_eq!(interrupted, fast.find_span(text.as_bytes(), 0, true, &mut room, None, &|| true));
    }

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % sides
        }

        fn of(&mut self, all: &[&str]) -> String {
            all[self.roll(all.len())].into()
        }

        fn term(&mut self, deep: usize) -> String {
            match self.roll(if deep == 0 { 10 } else { 20 }) {
                0..4 => self.of(&["a", "b", "c", "ab", "ba", "A"]),
                4 => self.of(&["\\w", "\\d", "\\s", "\\W", "."]),
                5 | 6 => self.of(&["[ab]", "[^a]", "[^ab\\n]", "[\\w-]", "[a-c]", "[^]", "[\\u00e9a]", "[^\\u00e9]"]),
                7 => self.of(&["^", "$", "\\b", "\\B"]),
                8 => self.of(&["\\1", "\\2", "\\n", "\\u00e9"]),
                9 => String::new(),
                10..15 => std::format!("({})", self.alternatives(deep - 1)),
                15 | 16 => std::format!("(?:{})", self.alternatives(deep - 1)),
                17 => std::format!("(?={})", self.alternatives(deep - 1)),
                18 => std::format!("(?!{})", self.alternatives(deep - 1)),
                _ => std::format!("({}{})", self.of(&["?<=", "?<!"]), self.alternatives(deep - 1)),
            }
        }

        fn sequence(&mut self, deep: usize) -> String {
            (0..=self.roll(2))
                .map(|_| {
                    let term = self.term(deep);
                    let times = match self.roll(3) {
                        0 => self.of(&["*", "+", "?", "*?", "+?", "??", "{2}", "{1,2}", "{2,}", "{0,2}?", "{1,3}?"]),
                        _ => String::new(),
                    };
                    let once = term.starts_with(['^', '$']) || term.starts_with("\\b") || term.starts_with("\\B") || term.starts_with("(?<=") || term.starts_with("(?<!");
                    let several = once || term.len() > 1 && !term.starts_with(['(', '[', '\\']);
                    if times.is_empty() || term.is_empty() { term } else if several { std::format!("(?:{term}){times}") } else { term + &times }
                })
                .collect()
        }

        fn alternatives(&mut self, deep: usize) -> String {
            let first = self.sequence(deep);
            (0..self.roll(3)).fold(first, |all, _| all + "|" + &self.sequence(deep))
        }
    }

    #[test]
    fn finds_what_the_general_matcher_finds() {
        let rounds = std::env::var("REGRESS_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(4000);
        let seed = std::env::var("REGRESS_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(0x2545_F491_4F6C_DD1D);
        let mut dice = Dice(seed);
        const DEEP: usize = 2;
        for _ in 0..rounds {
            let pattern = dice.alternatives(DEEP);
            let flags = dice.of(&["", "", "i", "m", "im", "s"]);
            for _ in 0..4 {
                let text: String = (0..dice.roll(12)).map(|_| dice.of(&["a", "b", "a", "b", "c", "A", "-", " ", "\n", "1", "\u{e9}", "\u{2028}"])).collect();
                check(&pattern, &flags, &text);
            }
        }
    }

    #[test]
    fn finds_tokens() {
        let text = "var a = 'x\\'y', b = \"\\\\\"; /* c */ if (a !== 0x1F && b) { return `t` + 12.5; } // end\n<div class=\"a b\" id='c'>**x** __y__</div>";
        for pattern in [
            r"\s+|//.*|/\*[^]*?\*/|'(?:\\.|[^'\\])*'|"
                .to_string()
                + r#""(?:\\.|[^"\\])*"|`[^`]*`|0x[\da-f]+|\d+(?:\.\d+)?|[$\w]+|[!=]==?|&&|\|\||[^\s\w]"#,
            r#"<(/?)([a-z][\w-]*)((?:\s+[\w-]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'>]+))?)*)\s*(/?)>"#.to_string(),
            r"(\*\*|__)(?=\S)([^\r]*?\S[*_]*)\1".to_string(),
            r"\b(\w+)\s*=\s*(?=\S)(['`]?)(.*?)\2".to_string(),
        ] {
            ["", "i"].into_iter().for_each(|flags| check(&pattern, flags, text));
        }
    }

    #[test]
    fn finds_texts() {
        let text = "abcabd aab abdabcabx".repeat(3);
        for from in 0..text.len() {
            for to in from..=text.len() {
                for hay in [&text[..], &text[from / 2..], &text[..to]] {
                    assert_eq!(super::find_text(hay.as_bytes(), text[from..to].as_bytes()), hay.find(&text[from..to]));
                }
            }
        }
    }

    #[test]
    fn tries_no_way_twice() {
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        let many = "a".repeat(300);
        for (pattern, end, found) in [
            ("^(a+)+$", "!", None),
            ("^(a|a)*$", "!", None),
            ("(a|aa)+$", "!", None),
            ("^(a*)*b", "!", None),
            ("^(a*){2,}b", "!", None),
            ("^(?:a|a?){3,7}(a|a)*?$", "!", None),
            ("^(?:(a+)+|b){0,40}$", "!", None),
            ("^(?=(a+)+$)", "!", None),
            ("^(?!(a+)+$)a", "!", Some(0..1)),
            ("(?<=^(a+)+)b", "!b", None),
            ("^(?:(?=(a+)+!)a)+b", "!", None),
            ("^(\\w+\\s?)*$", "!", None),
            ("(a)\\1(?:a+)+$", "!", None),
            ("^(a+)+!", "!", Some(0..301)),
            ("^(a+)+\\1$", "!", None),
            ("^(?:(a|b)\\1|a|a)*$", "!", None),
        ] {
            let fast = Fast::new(&Regex::new(pattern).expect("a pattern")).expect("a short pattern");
            let asked = core::cell::Cell::new(0);
            let much = || asked.replace(asked.get() + 1) > 50_000;
            let text = units(&(many.clone() + end));
            assert_eq!(fast.find(&text, 0, false, &mut Room::default(), None, &much), Ok(found), "/{pattern}/");
        }
    }

    #[test]
    fn ends_when_told() {
        let re = Regex::new("(?:a|a)*b").expect("a pattern");
        let fast = Fast::new(&re).expect("a short pattern");
        let (mut room, units) = (Room::default(), [b'a'; 40]);
        assert_eq!(fast.find(&units, 0, false, &mut room, Some(10_000), &|| false), Err(super::Left::Steps));
        assert_eq!(fast.find(&units, 0, false, &mut room, None, &|| true), Err(super::Left::Halt(crate::Halt::Stopped)));
    }
}
