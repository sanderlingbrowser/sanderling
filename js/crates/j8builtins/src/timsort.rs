//! The sort that V8 uses for arrays, comparison for comparison: scripts can see which elements are compared, and a comparison function that
//! contradicts itself (`() => Math.random() - 0.5`, or one that returns a boolean) gives the order that pages were tested with.
//!
//! It is Python's sort by Tim Peters: it looks for runs that are in order already, makes short ones longer by insertion, and merges them, faster where
//! many elements in a row come from the same run.

use alloc::vec::Vec;

/// So many elements in a row from one run make the merge look farther ahead.
const WINS: usize = 7;

/// A part of the elements that is in order.
#[derive(Clone, Copy)]
struct Run {
    base: usize,
    len: usize,
}

struct Sort<'v, T, L> {
    v: &'v mut [T],
    less: L,
    gallop: usize,
    runs: Vec<Run>,
}

/// Sorts `v` by `less`, which says whether the first is to come before the second. After an error the order is any.
pub(crate) fn sort<T: Copy, E>(v: &mut [T], less: impl FnMut(T, T) -> Result<bool, E>) -> Result<(), E> {
    if v.len() < 2 {
        return Ok(());
    }
    let mut sort = Sort { v, less, gallop: WINS, runs: Vec::new() };
    let (mut low, mut left) = (0, sort.v.len());
    let least = least_run(left);
    while left > 0 {
        let mut len = sort.count_run(low, low + left)?;
        if len < least {
            let forced = least.min(left);
            sort.insert(low, low + len, low + forced)?;
            len = forced;
        }
        sort.runs.push(Run { base: low, len });
        sort.collapse()?;
        low += len;
        left -= len;
    }
    while sort.runs.len() > 1 {
        let n = sort.runs.len() - 2;
        let n = if n > 0 && sort.runs[n - 1].len < sort.runs[n + 1].len { n - 1 } else { n };
        sort.merge_at(n)?;
    }
    Ok(())
}

/// The shortest run to merge, so that there are about as many as a power of two.
fn least_run(mut n: usize) -> usize {
    let mut rest = 0;
    while n >= 64 {
        rest |= n & 1;
        n >>= 1;
    }
    n + rest
}

/// The first place in `v` whose element does not come before `key`, looked for from `hint` on.
fn gallop_left<T: Copy, E>(less: &mut impl FnMut(T, T) -> Result<bool, E>, key: T, v: &[T], hint: usize) -> Result<usize, E> {
    let (mut last, mut offset) = (0, 1);
    let (mut from, mut to);
    if less(v[hint], key)? {
        let most = v.len() - hint;
        while offset < most && less(v[hint + offset], key)? {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (from, to) = (hint + last + 1, hint + offset.min(most));
    } else {
        let most = hint + 1;
        while offset < most && !less(v[hint - offset], key)? {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (from, to) = (hint + 1 - offset.min(most), hint - last);
    }
    while from < to {
        let middle = from + (to - from) / 2;
        if less(v[middle], key)? { from = middle + 1 } else { to = middle }
    }
    Ok(to)
}

/// The first place in `v` whose element comes after `key`, looked for from `hint` on.
fn gallop_right<T: Copy, E>(less: &mut impl FnMut(T, T) -> Result<bool, E>, key: T, v: &[T], hint: usize) -> Result<usize, E> {
    let (mut last, mut offset) = (0, 1);
    let (mut from, mut to);
    if less(key, v[hint])? {
        let most = hint + 1;
        while offset < most && less(key, v[hint - offset])? {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (from, to) = (hint + 1 - offset.min(most), hint - last);
    } else {
        let most = v.len() - hint;
        while offset < most && !less(key, v[hint + offset])? {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (from, to) = (hint + last + 1, hint + offset.min(most));
    }
    while from < to {
        let middle = from + (to - from) / 2;
        if less(key, v[middle])? { to = middle } else { from = middle + 1 }
    }
    Ok(to)
}

impl<T: Copy, E, L: FnMut(T, T) -> Result<bool, E>> Sort<'_, T, L> {
    /// How long the run is that begins at `low`, which is turned around if it goes down.
    fn count_run(&mut self, low: usize, high: usize) -> Result<usize, E> {
        if low + 1 == high {
            return Ok(1);
        }
        let down = (self.less)(self.v[low + 1], self.v[low])?;
        let mut end = low + 2;
        while end < high && (self.less)(self.v[end], self.v[end - 1])? == down {
            end += 1;
        }
        if down {
            self.v[low..end].reverse();
        }
        Ok(end - low)
    }

    /// Has all of `low..high` be one run, of which `low..start` is one already.
    fn insert(&mut self, low: usize, start: usize, high: usize) -> Result<(), E> {
        for at in start.max(low + 1)..high {
            let pivot = self.v[at];
            let (mut left, mut right) = (low, at);
            while left < right {
                let middle = left + (right - left) / 2;
                if (self.less)(pivot, self.v[middle])? { right = middle } else { left = middle + 1 }
            }
            self.v.copy_within(left..at, left + 1);
            self.v[left] = pivot;
        }
        Ok(())
    }

    /// Whether run `n` is where merging later would be no better than now.
    fn is_short(&self, n: usize) -> bool {
        n < 2 || self.runs[n - 2].len > self.runs[n - 1].len + self.runs[n].len
    }

    fn collapse(&mut self) -> Result<(), E> {
        while self.runs.len() > 1 {
            let n = self.runs.len() - 2;
            if !self.is_short(n + 1) || !self.is_short(n) {
                let n = if self.runs[n - 1].len < self.runs[n + 1].len { n - 1 } else { n };
                self.merge_at(n)?;
            } else if self.runs[n].len <= self.runs[n + 1].len {
                self.merge_at(n)?;
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Merges runs `n` and `n + 1`.
    fn merge_at(&mut self, n: usize) -> Result<(), E> {
        let (mut a, mut b) = (self.runs[n], self.runs[n + 1]);
        self.runs[n].len += b.len;
        self.runs.remove(n + 1);
        // What is in its place already stays there.
        let skipped = gallop_right(&mut self.less, self.v[b.base], &self.v[a.base..a.base + a.len], 0)?;
        a = Run { base: a.base + skipped, len: a.len - skipped };
        if a.len == 0 {
            return Ok(());
        }
        b.len = gallop_left(&mut self.less, self.v[a.base + a.len - 1], &self.v[b.base..b.base + b.len], b.len - 1)?;
        if b.len == 0 {
            return Ok(());
        }
        if a.len <= b.len { self.merge_low(a, b) } else { self.merge_high(a, b) }
    }

    /// Merges from the front, with run `a` set aside.
    fn merge_low(&mut self, a: Run, b: Run) -> Result<(), E> {
        let aside = self.v[a.base..a.base + a.len].to_vec();
        let (mut to, mut i, mut j) = (a.base + 1, 0, b.base + 1);
        let end = b.base + b.len;
        self.v[a.base] = self.v[b.base];
        let merged = 'merge: {
            if j == end || aside.len() == 1 {
                break 'merge Ok(());
            }
            loop {
                let (mut a_wins, mut b_wins) = (0, 0);
                loop {
                    match (self.less)(self.v[j], aside[i]) {
                        Err(e) => break 'merge Err(e),
                        Ok(true) => {
                            self.v[to] = self.v[j];
                            (to, j, a_wins, b_wins) = (to + 1, j + 1, 0, b_wins + 1);
                            if j == end {
                                break 'merge Ok(());
                            }
                            if b_wins >= self.gallop {
                                break;
                            }
                        }
                        Ok(false) => {
                            self.v[to] = aside[i];
                            (to, i, a_wins, b_wins) = (to + 1, i + 1, a_wins + 1, 0);
                            if aside.len() - i == 1 {
                                break 'merge Ok(());
                            }
                            if a_wins >= self.gallop {
                                break;
                            }
                        }
                    }
                }
                self.gallop += 1;
                loop {
                    self.gallop = (self.gallop - 1).max(1);
                    a_wins = match gallop_right(&mut self.less, self.v[j], &aside[i..], 0) {
                        Ok(n) => n,
                        Err(e) => break 'merge Err(e),
                    };
                    self.v[to..to + a_wins].copy_from_slice(&aside[i..i + a_wins]);
                    (to, i) = (to + a_wins, i + a_wins);
                    // None are left if the comparisons contradict each other.
                    if a_wins > 0 && aside.len() - i <= 1 {
                        break 'merge Ok(());
                    }
                    self.v[to] = self.v[j];
                    (to, j) = (to + 1, j + 1);
                    if j == end {
                        break 'merge Ok(());
                    }
                    b_wins = match gallop_left(&mut self.less, aside[i], &self.v[j..end], 0) {
                        Ok(n) => n,
                        Err(e) => break 'merge Err(e),
                    };
                    self.v.copy_within(j..j + b_wins, to);
                    (to, j) = (to + b_wins, j + b_wins);
                    if j == end {
                        break 'merge Ok(());
                    }
                    self.v[to] = aside[i];
                    (to, i) = (to + 1, i + 1);
                    if aside.len() - i == 1 {
                        break 'merge Ok(());
                    }
                    if a_wins < WINS && b_wins < WINS {
                        break;
                    }
                }
                self.gallop += 1;
            }
        };
        // The rest of `b`, if any, goes before that of `a`, which is one element then.
        self.v.copy_within(j..end, to);
        to += end - j;
        self.v[to..to + aside.len() - i].copy_from_slice(&aside[i..]);
        merged
    }

    /// Merges from the end, with run `b` set aside.
    fn merge_high(&mut self, a: Run, b: Run) -> Result<(), E> {
        let aside = self.v[b.base..b.base + b.len].to_vec();
        // How many of each are left, and the place after the next to fill.
        let (mut i, mut j, mut to) = (a.len - 1, aside.len(), b.base + b.len - 1);
        let base = a.base;
        self.v[to] = self.v[base + i];
        let merged = 'merge: {
            if i == 0 || j == 1 {
                break 'merge Ok(());
            }
            loop {
                let (mut a_wins, mut b_wins) = (0, 0);
                loop {
                    match (self.less)(aside[j - 1], self.v[base + i - 1]) {
                        Err(e) => break 'merge Err(e),
                        Ok(true) => {
                            self.v[to - 1] = self.v[base + i - 1];
                            (to, i, a_wins, b_wins) = (to - 1, i - 1, a_wins + 1, 0);
                            if i == 0 {
                                break 'merge Ok(());
                            }
                            if a_wins >= self.gallop {
                                break;
                            }
                        }
                        Ok(false) => {
                            self.v[to - 1] = aside[j - 1];
                            (to, j, a_wins, b_wins) = (to - 1, j - 1, 0, b_wins + 1);
                            if j == 1 {
                                break 'merge Ok(());
                            }
                            if b_wins >= self.gallop {
                                break;
                            }
                        }
                    }
                }
                self.gallop += 1;
                loop {
                    self.gallop = (self.gallop - 1).max(1);
                    a_wins = match gallop_right(&mut self.less, aside[j - 1], &self.v[base..base + i], i - 1) {
                        Ok(n) => i - n,
                        Err(e) => break 'merge Err(e),
                    };
                    self.v.copy_within(base + i - a_wins..base + i, to - a_wins);
                    (to, i) = (to - a_wins, i - a_wins);
                    if i == 0 {
                        break 'merge Ok(());
                    }
                    self.v[to - 1] = aside[j - 1];
                    (to, j) = (to - 1, j - 1);
                    if j == 1 {
                        break 'merge Ok(());
                    }
                    b_wins = match gallop_left(&mut self.less, self.v[base + i - 1], &aside[..j], j - 1) {
                        Ok(n) => j - n,
                        Err(e) => break 'merge Err(e),
                    };
                    self.v[to - b_wins..to].copy_from_slice(&aside[j - b_wins..j]);
                    (to, j) = (to - b_wins, j - b_wins);
                    if b_wins > 0 && j <= 1 {
                        break 'merge Ok(());
                    }
                    self.v[to - 1] = self.v[base + i - 1];
                    (to, i) = (to - 1, i - 1);
                    if i == 0 {
                        break 'merge Ok(());
                    }
                    if a_wins < WINS && b_wins < WINS {
                        break;
                    }
                }
                self.gallop += 1;
            }
        };
        self.v.copy_within(base..base + i, to - i);
        to -= i;
        self.v[to - j..to].copy_from_slice(&aside[..j]);
        merged
    }
}

/// The sort that V8 uses for typed arrays, comparison for comparison: halves, merged. `after` says whether the first is to come after the second.
pub(crate) fn halves<T: Copy, E>(v: &mut [T], mut after: impl FnMut(T, T) -> Result<bool, E>) -> Result<(), E> {
    if v.len() < 2 {
        return Ok(());
    }
    let mut from = v.to_vec();
    halves_into(&mut from, v, &mut after)
}

/// Sorts what both hold into `to`.
fn halves_into<T: Copy, E>(from: &mut [T], to: &mut [T], after: &mut impl FnMut(T, T) -> Result<bool, E>) -> Result<(), E> {
    let middle = to.len() / 2;
    if middle > 1 {
        halves_into(&mut to[..middle], &mut from[..middle], after)?;
    }
    if to.len() - middle > 1 {
        halves_into(&mut to[middle..], &mut from[middle..], after)?;
    }
    let (mut left, mut right) = (0, middle);
    for place in to.iter_mut() {
        let first = left < middle && (right >= from.len() || !after(from[left], from[right])?);
        let next = if first { &mut left } else { &mut right };
        *place = from[*next];
        *next += 1;
    }
    Ok(())
}
