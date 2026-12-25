//! Parsing a large program on several cores.
//!
//! The scan for the nesting of a text finds where statements of the program, or of a function in it, seem to start, and cuts the text up there. Other
//! threads parse the pieces while the scan goes on. The parser of the whole program then takes over the statements of each piece when it gets to where the
//! piece starts, in the grammar's context the piece was parsed in, and goes on behind it. What the scan took for a piece and is not one, the parser never
//! asks for, so the tree is always the one the parser would have made alone.

use alloc::boxed::Box;
use alloc::vec::Vec;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use oxc_allocator::Allocator;
use oxc_parser::{ParseOptions, Parser, Piece};
use oxc_span::SourceType;
use rustc_hash::FxHashMap;

use super::{STACK_BASE, STACK_PER_LEVEL, arena_for};
use crate::crew;
use crate::nesting::Stretch;

pub(crate) struct Pieces<'t> {
    text: &'t str,
    kind: SourceType,
    list: Mutex<List>,
    /// A piece was added or parsed, or a thread is done.
    changed: Condvar,
}

#[derive(Default)]
struct List {
    pieces: Vec<(Stretch, State)>,
    /// The places of the pieces in `pieces`, by where they start.
    starts: FxHashMap<u32, usize>,
    /// The first piece no thread has looked at.
    next: usize,
    /// No more pieces will be added.
    complete: bool,
    /// How many threads parse pieces.
    threads: usize,
    /// The syntax trees of the pieces, from the threads that are done.
    trees: Vec<Box<Allocator>>,
}

enum State {
    Waiting,
    /// A thread parses it.
    Parsing,
    /// Its statements, with the context they were parsed in; None when it is not what it seemed.
    Parsed(Option<(Piece<'static>, u16)>),
    /// The program has its statements, or parses them itself.
    Taken,
}

// SAFETY: a tree has no tie to a thread. One thread writes a piece's tree and never looks at it again once it is `Parsed`; the arenas are used by nobody
// but their thread until they are in `trees`.
unsafe impl Send for List {}

// SAFETY: the statements are in arenas that end up in `trees`, which `Pieces` says to keep for as long as the tree. They are parsed from the same text.
unsafe impl oxc_parser::Pieces for Pieces<'_> {
    fn take(&self, start: u32, context: u16) -> Option<Piece<'static>> {
        let mut list = self.list();
        let at = *list.starts.get(&start)?;
        while matches!(list.pieces[at].1, State::Parsing) {
            list = self.changed.wait(list).unwrap_or_else(PoisonError::into_inner);
        }
        match core::mem::replace(&mut list.pieces[at].1, State::Taken) {
            State::Parsed(Some((piece, of))) if of == context => Some(piece),
            _ => None,
        }
    }
}

impl<'t> Pieces<'t> {
    /// The shortest text worth it.
    const TEXT: usize = if cfg!(feature = "check-twice") { 256 } else { 96 << 10 };

    /// The most threads for one text, besides the one that asks: the checks that follow keep others busy.
    const THREADS: usize = 3;

    /// What nests deeper is left to the thread with the stack for the whole program.
    const LEVELS: usize = 1000;

    pub(super) fn new(text: &'t str, module: bool) -> Self {
        Self { text, kind: if module { SourceType::mjs() } else { SourceType::script() }, list: Mutex::default(), changed: Condvar::new() }
    }

    pub(super) fn options() -> ParseOptions {
        ParseOptions { parse_regular_expression: true, ..ParseOptions::default() }
    }

    /// How many threads to parse this text on, besides the one that asks.
    pub(crate) fn threads(text: &str) -> usize {
        static CORES: OnceLock<usize> = OnceLock::new();
        if text.len() < Self::TEXT {
            return 0;
        }
        let cores = *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, core::num::NonZero::get));
        (cores - 1).min(Self::THREADS).min(text.len() / (Self::TEXT / 2))
    }

    /// About how long a piece should be: short enough to share the work well, long enough for little of it to be about pieces.
    pub(super) fn size(&self) -> usize {
        if cfg!(feature = "check-twice") { 64 } else { (self.text.len() / 64).clamp(16 << 10, 64 << 10) }
    }

    /// Starts a thread that parses pieces until there will be no more.
    pub(super) fn help<'s>(&'s self, scope: &'s crew::Scope<'s, '_>) {
        self.list().threads += 1;
        if scope.spawn(STACK_BASE + Self::LEVELS * STACK_PER_LEVEL, || self.work()).is_err() {
            self.list().threads -= 1;
        }
    }

    pub(super) fn add(&self, piece: Stretch) {
        let Ok(start) = u32::try_from(piece.start) else { return };
        if piece.levels > Self::LEVELS || u32::try_from(piece.end).is_err() {
            return;
        }
        let mut list = self.list();
        let at = list.pieces.len();
        list.pieces.push((piece, State::Waiting));
        list.starts.insert(start, at);
        drop(list);
        self.changed.notify_one();
    }

    /// No more pieces will be added.
    pub(super) fn complete(&self) {
        self.list().complete = true;
        self.changed.notify_all();
    }

    /// The arenas with the trees of the pieces, to be kept for as long as the tree they went into. Nothing is taken from here any more.
    pub(super) fn trees(&self) -> Vec<Box<Allocator>> {
        let mut list = self.list();
        list.complete = true;
        list.next = list.pieces.len();
        self.changed.notify_all();
        while list.threads > 0 {
            list = self.changed.wait(list).unwrap_or_else(PoisonError::into_inner);
        }
        core::mem::take(&mut list.trees)
    }

    fn list(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        /// Reports the thread's end, also when it panics.
        struct Done<'p, 't>(&'p Pieces<'t>, Option<Box<Allocator>>, Option<usize>);
        impl Drop for Done<'_, '_> {
            fn drop(&mut self) {
                let mut list = self.0.list();
                list.threads -= 1;
                list.trees.extend(self.1.take());
                if let Some(at) = self.2 {
                    list.pieces[at].1 = State::Parsed(None);
                }
                self.0.changed.notify_all();
            }
        }
        let mut done = Done(self, Some(arena_for(self.text.len())), None);
        let mut list = self.list();
        loop {
            let Some(at) = (list.next..list.pieces.len()).find(|&i| matches!(list.pieces[i].1, State::Waiting)) else {
                if list.complete {
                    break;
                }
                list = self.changed.wait(list).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            list.next = at + 1;
            list.pieces[at].1 = State::Parsing;
            let piece = list.pieces[at].0;
            drop(list);
            done.2 = Some(at);
            let parsed = self.parse(done.1.as_deref().expect("taken at the end"), piece);
            list = self.list();
            list.pieces[at].1 = State::Parsed(parsed);
            done.2 = None;
            self.changed.notify_all();
        }
        drop(list);
    }

    fn parse(&self, arena: &Allocator, piece: Stretch) -> Option<(Piece<'static>, u16)> {
        // SAFETY: the arena is boxed, and whoever takes a piece keeps the arenas (`trees`) and the text for as long as the tree.
        let (arena, text) = unsafe { (&*core::ptr::from_ref::<Allocator>(arena), &*core::ptr::from_ref::<str>(self.text)) };
        let (start, end) = (u32::try_from(piece.start).ok()?, u32::try_from(piece.end).ok()?);
        Parser::new(arena, text, self.kind).with_options(Self::options()).parse_piece(start, end, piece.in_function)
    }
}
