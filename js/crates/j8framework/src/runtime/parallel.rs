use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::{Pool, Task as Job};

const PAR_MIN: usize = 1 << 14;

/// As `PAR_MIN`, in bytes for what takes about a nanosecond for each few of them: waking the threads takes tens of microseconds.
const PAR_SCAN_MIN: usize = 1 << 20;

const CHUNKS_PER_THREAD: usize = 2;

#[derive(Clone, Copy)]
pub struct Par<'p>(pub &'p dyn Pool);

impl Par<'_> {
    fn chunk(self, len: usize) -> usize {
        len.div_ceil(self.0.threads() * CHUNKS_PER_THREAD).max(1)
    }

    fn worth(self, len: usize) -> bool {
        len >= PAR_MIN && self.0.threads() > 1
    }

    pub fn map<T: Sync, R: Send + Default>(self, input: &[T], f: &(dyn Fn(&T) -> R + Sync)) -> Vec<R> {
        let mut out: Vec<R> = core::iter::repeat_with(R::default).take(input.len()).collect();
        if !self.worth(input.len()) {
            out.iter_mut().zip(input).for_each(|(o, x)| *o = f(x));
            return out;
        }
        let size = self.chunk(input.len());
        let jobs: Vec<Job<'_>> = out.chunks_mut(size).zip(input.chunks(size)).map(|(o, i)| Box::new(move || o.iter_mut().zip(i).for_each(|(o, x)| *o = f(x))) as Job<'_>).collect();
        self.0.run(jobs);
        out
    }

    pub fn chunks<T: Sync, R: Send + Default>(self, input: &[T], f: &(dyn Fn(&[T]) -> R + Sync)) -> Vec<R> {
        if !self.worth(input.len()) {
            return alloc::vec![f(input)];
        }
        let size = self.chunk(input.len());
        let mut out: Vec<R> = core::iter::repeat_with(R::default).take(input.len().div_ceil(size)).collect();
        let jobs: Vec<Job<'_>> = out.iter_mut().zip(input.chunks(size)).map(|(o, c)| Box::new(move || *o = f(c)) as Job<'_>).collect();
        self.0.run(jobs);
        out
    }

    pub fn each_mut<T: Send>(self, v: &mut [T], unit: usize, f: &(dyn Fn(&mut [T]) + Sync)) {
        let unit = unit.max(1);
        if core::mem::size_of_val(v) < PAR_SCAN_MIN || self.0.threads() == 1 {
            f(v);
            return;
        }
        let size = self.chunk(v.len() / unit) * unit;
        let jobs: Vec<Job<'_>> = v.chunks_mut(size).map(|c| Box::new(move || f(c)) as Job<'_>).collect();
        self.0.run(jobs);
    }

    pub fn find_first(self, n: usize, f: &(dyn Fn(core::ops::Range<usize>) -> Option<usize> + Sync)) -> Option<usize> {
        if !self.worth(n) {
            return f(0..n);
        }
        let size = self.chunk(n);
        let mut found: Vec<Option<usize>> = (0..n).step_by(size).map(|_| None).collect();
        let jobs: Vec<Job<'_>> = found.iter_mut().zip((0..n).step_by(size)).map(|(o, s)| Box::new(move || *o = f(s..(s + size).min(n))) as Job<'_>).collect();
        self.0.run(jobs);
        found.into_iter().flatten().min()
    }

    pub fn find_str(self, hay: &str, needle: &str) -> Option<usize> {
        // Most searches of a long text are for the end of the line or word at which they start
        const NEAR: usize = 1 << 14;
        // Both sides are UTF-8, so a byte match always starts on a char boundary
        let (hay, needle) = (hay.as_bytes(), needle.as_bytes());
        if hay.len() < PAR_SCAN_MIN || self.0.threads() == 1 || needle.is_empty() {
            return memchr::memmem::find(hay, needle);
        }
        let finder = memchr::memmem::Finder::new(needle);
        if let Some(i) = finder.find(&hay[..NEAR]) {
            return Some(i);
        }
        let finder = &finder;
        let size = hay.len().div_ceil(self.0.threads() * CHUNKS_PER_THREAD);
        let mut found: Vec<Option<usize>> = (0..hay.len()).step_by(size).map(|_| None).collect();
        let jobs: Vec<Job<'_>> = found
            .iter_mut()
            .zip((0..hay.len()).step_by(size))
            .map(|(o, s)| {
                Box::new(move || {
                    let end = (s + size + needle.len() - 1).min(hay.len());
                    *o = finder.find(&hay[s..end]).filter(|&i| i < size).map(|i| s + i);
                }) as Job<'_>
            })
            .collect();
        self.0.run(jobs);
        found.into_iter().flatten().min()
    }

    pub fn sort_by<T: Copy + Send + Sync>(self, v: &mut [T], cmp: &(dyn Fn(&T, &T) -> Ordering + Sync)) {
        if !self.worth(v.len()) {
            v.sort_by(cmp);
            return;
        }
        let size = self.chunk(v.len());
        let jobs: Vec<Job<'_>> = v.chunks_mut(size).map(|c| Box::new(move || c.sort_by(cmp)) as Job<'_>).collect();
        self.0.run(jobs);
        let mut buf = v.to_vec();
        let (mut src, mut dst): (&mut [T], &mut [T]) = (v, &mut buf);
        let mut width = size;
        let mut in_buf = false;
        while width < src.len() {
            let jobs: Vec<Job<'_>> = src
                .chunks(2 * width)
                .zip(dst.chunks_mut(2 * width))
                .map(|(s, d)| {
                    Box::new(move || {
                        let (l, r) = s.split_at(width.min(s.len()));
                        Self::merge(l, r, d, cmp);
                    }) as Job<'_>
                })
                .collect();
            self.0.run(jobs);
            core::mem::swap(&mut src, &mut dst);
            in_buf = !in_buf;
            width *= 2;
        }
        if in_buf {
            dst.copy_from_slice(src);
        }
    }

    fn merge<T: Copy>(l: &[T], r: &[T], out: &mut [T], cmp: &(dyn Fn(&T, &T) -> Ordering + Sync)) {
        let (mut i, mut j) = (0, 0);
        for o in out.iter_mut() {
            *o = if j >= r.len() || (i < l.len() && cmp(&l[i], &r[j]) != Ordering::Greater) {
                i += 1;
                l[i - 1]
            } else {
                j += 1;
                r[j - 1]
            };
        }
    }
}
