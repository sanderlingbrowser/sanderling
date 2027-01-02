/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! A profiler that takes samples, for the browser's developer tools.
//!
//! About every millisecond a thread of its own asks the engine for an interrupt, the same way as a
//! page is told to stop. The thread that runs scripts notices at its next safe point, after some
//! ten thousand instructions at most, and notes there which functions run. So machine code is
//! compiled and runs as it always does.
//!
//! - It cannot lose a real interrupt: all requests are one flag, and the hook that serves them always
//!   calls the interrupt callback too, which looks for itself whether there is something to do.
//! - It cannot keep a script from going on: there is at most one request at a time, the next one
//!   comes no sooner than after a pause, and the pause is at least four times as long as the last
//!   sample took.
//! - It takes no lock that the other thread could hold, and runs no code of the page.
//!
//! A native function, such as a sort or a layout, is not interrupted. The sample that waited for its
//! end counts for all the time since it was due, for the function that made the call.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub use j8::executor::SampledFunction as Function;

use super::{current, Cx};

const PAUSE: Duration = Duration::from_millis(1);
/// Of a deeper stack only the innermost functions are noted.
const MOST_FRAMES: usize = 200;
const MOST_NODES: usize = 100_000;
/// Enough for more than ten minutes of a script that never rests.
const MOST_SAMPLES: usize = 700_000;
/// Then nothing is asked for any more. The embedder may have forgotten to end it.
const LONGEST: Duration = Duration::from_secs(600);
const LONGEST_NAME: usize = 200;
const LONGEST_FILE: usize = 1000;

/// A function that was called from the one of the parent, as the root was not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node {
    /// Its place in [`Profile::functions`]. That of the root says nothing.
    pub function: u32,
    /// Its place among the nodes, which is before this one. The root has itself.
    pub parent: u32,
}

/// Times are microseconds since the profiler was started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at: u32,
    /// How much time up to then the sample stands for.
    pub length: u32,
    pub node: u32,
    /// Where the innermost function was, counted from 1, or 0 if that is not known.
    pub line: u32,
}

#[derive(Debug, Default)]
pub struct Profile {
    pub functions: Vec<Function>,
    /// The first is the root.
    pub nodes: Vec<Node>,
    pub samples: Vec<Sample>,
}

/// What both threads use. Times are nanoseconds since `started`.
struct Shared {
    started: Instant,
    /// When the sample that is due was asked for, or 0.
    asked: AtomicU64,
    /// The last moment before that at which one could have been asked for.
    since: AtomicU64,
    /// How long it took to take the last sample.
    cost: AtomicU64,
    /// Whether the thread has something to do. Otherwise no script can run.
    is_busy: AtomicBool,
    is_over: AtomicBool,
}

impl Shared {
    fn now(&self) -> u64 {
        // 0 has a meaning of its own.
        u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX).max(1)
    }

    fn ask_again_and_again(&self, interrupt: impl Fn()) {
        let mut last = self.now();
        while !self.is_over.load(Ordering::Relaxed) && self.started.elapsed() < LONGEST {
            let cost = Duration::from_nanos(self.cost.load(Ordering::Relaxed));
            thread::sleep(PAUSE.max(cost * 4));
            let now = self.now();
            if self.is_busy.load(Ordering::Relaxed) && self.asked.load(Ordering::Acquire) == 0 {
                self.since.store(last, Ordering::Relaxed);
                self.asked.store(now, Ordering::Release);
                interrupt();
            }
            last = now;
        }
    }
}

struct Sampler {
    shared: Arc<Shared>,
    /// What was asked for before this moment is out of date: no script ran then.
    not_before: u64,
    profile: Profile,
    /// Which of the functions has a number of the engine's.
    known: HashMap<u32, u32>,
    children: HashMap<(u32, u32), u32>,
    lines: HashMap<(u32, u32), u32>,
    stack: Vec<(u32, u32)>,
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.shared.is_over.store(true, Ordering::Relaxed);
    }
}

thread_local! {
    static IS_ON: Cell<bool> = const { Cell::new(false) };
    static SAMPLER: RefCell<Option<Sampler>> = const { RefCell::new(None) };
}

/// Starts to take samples of the scripts of this thread, which must have a runtime. Forgets those
/// from before. Returns false if that is not possible.
pub fn start() -> bool {
    stop();
    let shared = Arc::new(Shared {
        started: Instant::now(),
        asked: AtomicU64::new(0),
        since: AtomicU64::new(0),
        cost: AtomicU64::new(0),
        is_busy: AtomicBool::new(true),
        is_over: AtomicBool::new(false),
    });
    let (theirs, handle) = (shared.clone(), current().handle.clone());
    let asking = thread::Builder::new()
        .name("Profiler".into())
        .spawn(move || theirs.ask_again_and_again(|| handle.interrupt()));
    if asking.is_err() {
        return false;
    }
    let root = Node { function: 0, parent: 0 };
    SAMPLER.set(Some(Sampler {
        shared,
        not_before: 0,
        profile: Profile { nodes: vec![root], ..Profile::default() },
        known: HashMap::new(),
        children: HashMap::new(),
        lines: HashMap::new(),
        stack: Vec::new(),
    }));
    IS_ON.set(true);
    true
}

/// Ends it. None if it was not started.
pub fn stop() -> Option<Profile> {
    IS_ON.set(false);
    let mut sampler = SAMPLER.take()?;
    Some(std::mem::take(&mut sampler.profile))
}

/// To be called when the thread begins or ends something, with whether it goes on with something
/// else. A sample that was asked for while no script ran would otherwise count for the next script,
/// however short that is.
pub fn turn(is_busy: bool) {
    if !IS_ON.get() {
        return;
    }
    let is_idle = unsafe { &*current().executor }.is_idle();
    SAMPLER.with_borrow_mut(|sampler| {
        let Some(sampler) = sampler else { return };
        sampler.shared.is_busy.store(is_busy, Ordering::Relaxed);
        if is_idle {
            sampler.not_before = sampler.shared.now();
        }
    });
}

/// Takes the sample that is due, if one is.
#[inline]
pub(super) fn take(cx: &Cx) {
    if IS_ON.get() {
        SAMPLER.with_borrow_mut(|sampler| {
            if let Some(sampler) = sampler {
                sampler.take(cx);
            }
        });
    }
}

impl Sampler {
    fn take(&mut self, cx: &Cx) {
        let asked = self.shared.asked.load(Ordering::Acquire);
        if asked == 0 {
            return;
        }
        let now = self.shared.now();
        let since = self.shared.since.load(Ordering::Relaxed);
        if asked >= self.not_before && self.profile.samples.len() < MOST_SAMPLES {
            // The other thread may have slept for long before there was something to do.
            let pause = PAUSE.as_nanos() as u64;
            self.note(cx, now, since.max(self.not_before.saturating_sub(pause)));
        }
        let cost = self.shared.now().saturating_sub(now);
        self.shared.cost.store(cost, Ordering::Relaxed);
        self.shared.asked.store(0, Ordering::Release);
    }

    fn note(&mut self, cx: &Cx, now: u64, since: u64) {
        let executor = unsafe { &*cx.executor };
        self.stack.clear();
        let stack = &mut self.stack;
        executor.running_functions(MOST_FRAMES, |function, at| stack.push((function, at)));
        let Some(&(function, at)) = self.stack.first() else { return };
        let line = *self
            .lines
            .entry((function, at))
            .or_insert_with(|| executor.sampled_line(function, at));
        let mut node = 0;
        for index in (0..self.stack.len()).rev() {
            let function = self.stack[index].0;
            let functions = &mut self.profile.functions;
            let function = *self.known.entry(function).or_insert_with(|| {
                let mut found = executor.sampled_function(function).unwrap_or_default();
                found.name = shortened(&found.name, LONGEST_NAME).into();
                found.file = shortened(&found.file, LONGEST_FILE).into();
                functions.push(found);
                functions.len() as u32 - 1
            });
            let nodes = &mut self.profile.nodes;
            if let Some(&child) = self.children.get(&(node, function)) {
                node = child;
            } else if nodes.len() < MOST_NODES {
                nodes.push(Node { function, parent: node });
                let child = nodes.len() as u32 - 1;
                self.children.insert((node, function), child);
                node = child;
            } else {
                break;
            }
        }
        let micros = |nanos: u64| u32::try_from(nanos / 1000).unwrap_or(u32::MAX);
        self.profile.samples.push(Sample {
            at: micros(now),
            length: micros(now.saturating_sub(since)),
            node,
            line,
        });
    }
}

fn shortened(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_asked_for_twice_or_while_there_is_nothing_to_do() {
        let shared = Arc::new(Shared {
            started: Instant::now(),
            asked: AtomicU64::new(0),
            since: AtomicU64::new(0),
            cost: AtomicU64::new(0),
            is_busy: AtomicBool::new(false),
            is_over: AtomicBool::new(false),
        });
        let count = Arc::new(AtomicU64::new(0));
        let (theirs, counted) = (shared.clone(), count.clone());
        let asking = thread::spawn(move || {
            theirs.ask_again_and_again(|| {
                counted.fetch_add(1, Ordering::Relaxed);
            });
        });
        thread::sleep(Duration::from_millis(20));
        assert_eq!(count.load(Ordering::Relaxed), 0);
        shared.is_busy.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(50));
        // Nobody has served the first one.
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(shared.since.load(Ordering::Relaxed) < shared.asked.load(Ordering::Relaxed));
        shared.asked.store(0, Ordering::Release);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(count.load(Ordering::Relaxed), 2);
        shared.is_over.store(true, Ordering::Relaxed);
        asking.join().unwrap();
    }
}
