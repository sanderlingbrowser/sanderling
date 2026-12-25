//! Compute units: what an event loop's JavaScript and WebAssembly may still run, and the host's say once it is used up.

use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

use j8framework::Termination;

use crate::Executor;
use crate::event_loop::Bell;

/// Instructions of bytecode, or work of builtins worth as many, in one compute unit.
const WORK_PER_CU: i64 = 1_000_000;

/// Bytes in one storage unit.
const BYTES_PER_SU: usize = 128 << 10;

/// Decides what becomes of code whose compute units run out.
pub trait Meter {
    /// Called on the thread of the event loop when the units left fall to the level set with [`Purse::set_low`], when they are used up, and then again after
    /// every further unit. It cannot run JavaScript; it may [`Purse::add`].
    fn reached(&mut self, usage: &Usage) -> Verdict;
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Usage {
    /// The units left, rounded down: below zero for code that has run past its last one.
    pub cu: i64,
    /// The storage units in use, rounded up.
    pub su_current: usize,
    /// Whether [`Verdict::Pause`] can be carried out now: not inside a call from native code, such as the callback of a sort.
    pub pausable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Goes on, past the last unit if need be; what it uses then is owed, and taken from the units added next.
    Continue,
    /// Stops where it is until units are added, and then goes on from there. Where it cannot be stopped ([`Usage::pausable`]) this is
    /// [`Verdict::Continue`].
    Pause,
    /// Ends what is running with [`j8framework::Error::Terminated`].
    Terminate,
}

/// The compute units of an event loop, usable from any thread.
#[derive(Clone)]
pub struct Purse(Arc<Bell>);

impl Purse {
    pub(crate) fn new(bell: Arc<Bell>) -> Self {
        Self(bell)
    }

    /// Adds `cu` units, and has code go on that was paused for want of them.
    pub fn add(&self, cu: u32) {
        let units = self.0.units();
        units.left.fetch_add(i64::from(cu) * WORK_PER_CU, Ordering::SeqCst);
        units.changes.fetch_add(1, Ordering::SeqCst);
        if units.paused.swap(false, Ordering::SeqCst) {
            self.0.ring();
        }
    }

    /// The units left, rounded down: below zero when more was used than there was. What the slice running now has used is not in it yet.
    pub fn left(&self) -> i64 {
        self.0.units().left.load(Ordering::SeqCst).div_euclid(WORK_PER_CU)
    }

    /// Has the meter asked also when no more than `cu` units are left.
    pub fn set_low(&self, cu: u32) {
        let units = self.0.units();
        units.low.store(i64::from(cu) * WORK_PER_CU, Ordering::SeqCst);
        units.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether code waits for units.
    pub fn is_paused(&self) -> bool {
        self.0.units().paused.load(Ordering::SeqCst)
    }
}

/// The part of the account that other threads reach, counted in instructions.
#[derive(Default)]
pub(crate) struct Units {
    left: AtomicI64,
    low: AtomicI64,
    /// Counts the calls that change `left` or `low` from outside.
    changes: AtomicU64,
    paused: AtomicBool,
}

impl Units {
    pub(crate) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub(crate) fn go_on(&self) -> bool {
        self.paused.swap(false, Ordering::SeqCst)
    }
}

/// An event loop's meter, with what its own thread keeps of the account.
pub(crate) struct Metering<'p> {
    bell: Weak<Bell>,
    host: RefCell<Box<dyn Meter + Send + 'p>>,
    /// The host is asked when no more than this is left.
    ask_at: Cell<i64>,
    /// `Units::changes` when `ask_at` was set.
    seen: Cell<Option<u64>>,
    /// What executions still running inside others have used, which no slice has paid for.
    open: Cell<usize>,
}

impl<'p> Metering<'p> {
    pub(crate) fn new(bell: &Arc<Bell>, host: Box<dyn Meter + Send + 'p>) -> Self {
        Self { bell: Arc::downgrade(bell), host: RefCell::new(host), ask_at: Cell::new(0), seen: Cell::new(None), open: Cell::new(0) }
    }

    pub(crate) fn pay(&self, used: usize) {
        if let Some(bell) = self.bell.upgrade() {
            bell.units().left.fetch_sub(i64::try_from(used).unwrap_or(i64::MAX), Ordering::SeqCst);
        }
    }

    pub(crate) fn open(&self) -> &Cell<usize> {
        &self.open
    }

    /// Asks the host when it is time to, with `owed` used and not paid for besides what is open. True when the code is to pause.
    pub(crate) fn check(&self, stop: &Termination, heap_used: impl FnOnce() -> usize, owed: usize, pausable: bool) -> bool {
        let Some(bell) = self.bell.upgrade() else { return false };
        let units = bell.units();
        let changes = units.changes.load(Ordering::SeqCst);
        let used = i64::try_from(self.open.get().saturating_add(owed)).unwrap_or(i64::MAX);
        let left = units.left.load(Ordering::SeqCst).saturating_sub(used);
        if self.seen.replace(Some(changes)) != Some(changes) {
            let low = units.low.load(Ordering::SeqCst);
            self.ask_at.set(if left > low { low } else { left.min(0) });
        }
        if left > self.ask_at.get() || stop.is_terminating() {
            return false;
        }
        self.ask_at.set(if left > 0 { 0 } else { left.saturating_sub(WORK_PER_CU) });
        let usage = Usage { cu: left.div_euclid(WORK_PER_CU), su_current: heap_used().div_ceil(BYTES_PER_SU), pausable };
        match self.host.borrow_mut().reached(&usage) {
            Verdict::Pause if pausable => {
                units.paused.store(true, Ordering::SeqCst);
                // Units added since the account was read are not waited for
                if units.changes.load(Ordering::SeqCst) != changes {
                    units.paused.store(false, Ordering::SeqCst);
                }
                units.is_paused()
            }
            Verdict::Continue | Verdict::Pause => false,
            Verdict::Terminate => {
                // What runs next has no unit of grace
                self.ask_at.set(left);
                stop.request();
                false
            }
        }
    }
}

impl<'p> Executor<'p> {
    pub(crate) fn set_meter(&mut self, meter: Option<Metering<'p>>) {
        self.meter = meter;
    }

    /// Takes from the units left what ran outside a slice.
    pub(crate) fn pay_owed(&self) {
        let used = self.owed.take();
        if let Some(m) = &self.meter {
            m.pay(used);
        }
    }

    /// Whether the next slice has to wait for units, by the host's word.
    pub(crate) fn has_to_wait(&self, isolate: &j8framework::Isolate<'p>) -> bool {
        self.meter.as_ref().is_some_and(|m| m.check(&isolate.handle().0, || isolate.heap_used(), 0, true))
    }
}
