//! Resolving the names of a large program on several cores.
//!
//! The walk leaves statements and functions of some length to other threads, with the scopes that are around them. What a walk finds out is keyed by the
//! place in the text, and does not depend on what is found elsewhere, so in the end it only has to be put together. The one exception is
//! `Resolver::arguments`.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::NonNull;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use oxc_allocator::Allocator;
use oxc_ast::ast::{ArrowFunctionExpression, Function, Statement};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::crew;
use crate::early::{Place, Supers};
use crate::js::{STACK_BASE, STACK_PER_LEVEL, stack_address};
use crate::scope::{Key, Level, Resolver};

/// A part of the program to go over.
pub(crate) enum Work<'a> {
    /// Statements one after another.
    Statements(&'a [Statement<'a>]),
    Function(&'a Function<'a>, bool, Supers),
    Arrow(&'a ArrowFunctionExpression<'a>),
}

/// Where the walk was when it left some work.
struct Task<'a> {
    work: Work<'a>,
    levels: Vec<Level<'a>>,
    funcs: u32,
    func: u32,
    strict: bool,
    async_generator: bool,
    place: Place,
    labels: Vec<(&'a str, bool)>,
    /// The native stack the walk had taken.
    stack: usize,
}

/// What a walk found.
#[derive(Default)]
pub(crate) struct Found {
    pub used: HashSet<Key>,
    pub captured: HashSet<Key>,
    pub suspends: HashMap<u32, u32>,
    pub writes: HashMap<Key, u32>,
    pub arguments: Vec<(Key, Vec<Key>)>,
    pub suspend_count: u32,
    pub eval_fns: HashMap<u32, bool>,
    pub eval_this: HashSet<Key>,
    pub doubt: bool,
    pub stack: usize,
}

pub(crate) struct Share {
    /// About how long the text of a task is.
    size: usize,
    tasks: Mutex<Tasks>,
    /// A task was added, or the last one is done.
    changed: Condvar,
}

#[derive(Default)]
struct Tasks {
    waiting: Vec<Task<'static>>,
    /// Those waiting, and those being done; the walk of the whole program counts too.
    open: usize,
    found: Vec<Found>,
}

// SAFETY: a task refers to the syntax tree, the text and names in arenas that outlive the threads (see `Resolver::walk_with`). The tree has `Cell`s, which
// nobody writes or reads while names are resolved. Its arena is not used by those who read it.
unsafe impl Send for Tasks {}

impl Share {
    fn tasks(&self) -> MutexGuard<'_, Tasks> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A task to do. None when all are done.
    fn next(&self) -> Option<Task<'static>> {
        let mut tasks = self.tasks();
        loop {
            if let Some(t) = tasks.waiting.pop() {
                return Some(t);
            }
            if tasks.open == 0 {
                return None;
            }
            tasks = self.changed.wait(tasks).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn done(&self) {
        let mut tasks = self.tasks();
        tasks.open -= 1;
        if tasks.open == 0 {
            self.changed.notify_all();
        }
    }
}

/// Reports a task as done, also when it panics: the other threads would wait for ever.
struct Open<'s>(&'s Share);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.done();
    }
}

/// Memory for the names that only a thread's own walks use.
struct Arena(Allocator);

// SAFETY: it is given to one thread before that starts, and used by no other until it ends.
unsafe impl Sync for Arena {}

impl<'a> Resolver<'a> {
    /// Walks the whole program with the help of `threads` others. `levels` tells how deeply the text nests.
    pub(super) fn walk_with(&mut self, threads: usize, levels: usize, stmts: &'a [Statement<'a>]) {
        let size = if cfg!(feature = "check-twice") { 64 } else { (self.text.len() / 256).clamp(8 << 10, 32 << 10) };
        let share = Share { size, tasks: Mutex::new(Tasks { open: 1, ..Tasks::default() }), changed: Condvar::new() };
        // Names in these are among the scopes of tasks that other threads do, so they last until all are done
        let arenas: Vec<Arena> = (0..threads).map(|_| Arena(Allocator::default())).collect();
        // SAFETY: only makes it last longer in name: the walks of the other threads end in the scope below.
        let text = unsafe { core::mem::transmute::<&'a str, &'static str>(self.text) };
        let evals = Arc::clone(&self.evals);
        crew::scope(|s| {
            for arena in &arenas {
                let share = &share;
                let evals = Arc::clone(&evals);
                let help = move || {
                    // SAFETY: as above, and the arena is this thread's.
                    let alloc = unsafe { &*core::ptr::from_ref::<Allocator>(&{ arena }.0) };
                    let mut r = Resolver::<'static>::new(text, alloc, false);
                    r.evals = evals;
                    r.share = Some(NonNull::from(share));
                    r.help(share);
                    share.tasks().found.push(r.found());
                };
                // Without the thread the others do its work
                let _ = s.spawn(STACK_BASE + levels * STACK_PER_LEVEL, help);
            }
            self.share = Some(NonNull::from(&share));
            {
                let _open = Open(&share);
                self.statements(stmts);
            }
            self.help(&share);
        });
        self.share = None;
        for found in share.tasks.into_inner().unwrap_or_else(PoisonError::into_inner).found {
            self.merge(found);
        }
        self.settle();
    }

    fn help(&mut self, share: &Share) {
        while let Some(task) = share.next() {
            let _open = Open(share);
            // SAFETY: only makes it last shorter.
            self.perform(unsafe { core::mem::transmute::<Task<'static>, Task<'a>>(task) });
        }
    }

    fn perform(&mut self, t: Task<'a>) {
        self.stack_before = self.stack_used();
        self.stack_outer = t.stack;
        self.stack = (stack_address(), usize::MAX);
        let levels = core::mem::replace(&mut self.levels, t.levels);
        let outer = (self.funcs, self.func, self.strict, self.async_generator);
        (self.funcs, self.func, self.strict, self.async_generator) = (t.funcs, t.func, t.strict, t.async_generator);
        let place = self.move_to(t.place);
        self.labels = t.labels;
        match t.work {
            Work::Statements(stmts) => self.statements_here(stmts),
            Work::Function(f, self_name, supers) => self.function_here(f, self_name, supers),
            Work::Arrow(a) => self.arrow_here(a),
        }
        self.move_back(place);
        (self.funcs, self.func, self.strict, self.async_generator) = outer;
        self.levels = levels;
    }

    /// The size of the tasks to share, when there is anyone to share them with.
    fn shares(&self) -> Option<usize> {
        // SAFETY: `walk_with` keeps it for as long as the walk.
        self.share.map(|s| unsafe { s.as_ref() }.size)
    }

    /// Whether to leave a function to others: not when it is short, nor when it is so long that its statements will be.
    #[inline]
    pub(super) fn leave_to_others(&self, span: Span, resumable: bool) -> bool {
        self.share.is_some() && self.shares().is_some_and(|size| span.size() as usize >= size && (resumable || (span.size() as usize) < 2 * size))
    }

    /// Whether statements are so long that parts of them are to be left to others. Those of a generator or an `async` function are not: it counts what is in
    /// them. The program counts too, but at the end (see `merge`).
    #[inline]
    pub(super) fn may_split(&self, stmts: &[Statement<'_>]) -> bool {
        self.share.is_some() && !self.place.resumable && self.shares().is_some_and(|size| extent(stmts) >= 2 * size)
    }

    pub(super) fn split(&mut self, stmts: &'a [Statement<'a>]) {
        let size = self.shares().unwrap_or(usize::MAX);
        let mut from = 0;
        for (i, s) in stmts.iter().enumerate() {
            if s.span().size() as usize >= 2 * size {
                self.statements_here(&stmts[from..i]);
                self.statement(s);
                from = i + 1;
            } else if extent(&stmts[from..=i]) >= size {
                self.share(Work::Statements(&stmts[from..=i]));
                from = i + 1;
            }
        }
        self.statements_here(&stmts[from..]);
    }

    pub(super) fn share(&mut self, work: Work<'a>) {
        let Some(share) = self.share else { unreachable!("work is only left where others are") };
        self.shared = true;
        let task = Task {
            work,
            levels: self.levels.clone(),
            funcs: self.funcs,
            func: self.func,
            strict: self.strict,
            async_generator: self.async_generator,
            place: self.place,
            labels: self.labels.clone(),
            stack: self.stack_outer + self.stack.0.saturating_sub(stack_address()),
        };
        // SAFETY: `walk_with` keeps it for as long as the walk.
        let share = unsafe { share.as_ref() };
        // SAFETY: it is done before `walk_with` returns, and what it refers to lasts longer than that.
        let task = unsafe { core::mem::transmute::<Task<'a>, Task<'static>>(task) };
        let mut tasks = share.tasks();
        tasks.waiting.push(task);
        tasks.open += 1;
        drop(tasks);
        share.changed.notify_one();
    }
}

/// How much text statements take.
fn extent(stmts: &[Statement<'_>]) -> usize {
    match stmts {
        [] => 0,
        [first, .., last] => last.span().end.saturating_sub(first.span().start) as usize,
        [one] => one.span().size() as usize,
    }
}
