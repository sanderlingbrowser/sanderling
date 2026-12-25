use alloc::boxed::Box;
use alloc::sync::Arc;
use core::fmt;
use core::ops::ControlFlow;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

use crate::PushList;

struct Node<T> {
    value: Option<Arc<T>>,
    next: AtomicPtr<Node<T>>,
}

impl<T> Node<T> {
    fn new(value: Option<Arc<T>>) -> *mut Self {
        Box::into_raw(Box::new(Self { value, next: AtomicPtr::new(ptr::null_mut()) }))
    }
}

/// A node no longer in the list, freed once no thread can still be reading it.
struct Retired<T>(*mut Node<T>);

unsafe impl<T: Send + Sync> Send for Retired<T> {}

impl<T> Drop for Retired<T> {
    fn drop(&mut self) {
        drop(unsafe { Box::from_raw(self.0) });
    }
}

/// A list in the order of pushing, whose elements may leave from anywhere. An element says itself, in atomics of its own, whether it is over;
/// [`Roster::prune`] takes those that are out of the list. No operation waits for another one: a thread that finds the list being pruned leaves it at that.
///
/// `head` is a node without a value, and `tail` only ever moves towards the end. The last node is never taken out, nor is any from `tail` on, so that
/// `tail` never names a node that is out. What was taken out is freed by a thread that leaves as the only one inside.
pub struct Roster<T> {
    head: *mut Node<T>,
    tail: AtomicPtr<Node<T>>,
    len: AtomicUsize,
    pruning: AtomicBool,
    inside: AtomicUsize,
    retired: PushList<Retired<T>>,
}

unsafe impl<T: Send + Sync> Sync for Roster<T> {}

unsafe impl<T: Send + Sync> Send for Roster<T> {}

struct Inside<'r, T>(&'r Roster<T>);

impl<T> Drop for Inside<'_, T> {
    fn drop(&mut self) {
        // Taken before leaving: whoever could still read these nodes came in before they were taken out, and is counted
        let retired = self.0.retired.take();
        if self.0.inside.fetch_sub(1, Ordering::SeqCst) == 1 {
            drop(retired);
            return;
        }
        for node in retired {
            let _ = self.0.retired.push(node);
        }
    }
}

impl<T> Default for Roster<T> {
    fn default() -> Self {
        let head = Node::new(None);
        Self { head, tail: AtomicPtr::new(head), len: AtomicUsize::new(0), pruning: AtomicBool::new(false), inside: AtomicUsize::new(0), retired: PushList::default() }
    }
}

impl<T> Roster<T> {
    fn enter(&self) -> Inside<'_, T> {
        self.inside.fetch_add(1, Ordering::SeqCst);
        Inside(self)
    }

    /// Put `value` at the end. What the caller reads after this (`SeqCst`) and what a thread wrote before it walked the list without finding `value`
    /// are ordered: the caller sees that write.
    pub fn push(&self, value: Arc<T>) {
        let _inside = self.enter();
        let node = Node::new(Some(value));
        self.len.fetch_add(1, Ordering::Relaxed);
        let seen = self.tail.load(Ordering::SeqCst);
        let mut last = seen;
        loop {
            match unsafe { &(*last).next }.compare_exchange(ptr::null_mut(), node, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(next) => last = next,
            }
        }
        // Lost to a thread that moved it already: the next push walks the rest
        let _ = self.tail.compare_exchange(seen, node, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// The elements in order, those that are over included, until `f` breaks.
    pub fn walk(&self, mut f: impl FnMut(&Arc<T>) -> ControlFlow<()>) {
        let _inside = self.enter();
        let mut at = unsafe { &(*self.head).next }.load(Ordering::SeqCst);
        while let Some(node) = unsafe { at.as_ref() } {
            if node.value.as_ref().is_some_and(|v| f(v).is_break()) {
                return;
            }
            at = node.next.load(Ordering::SeqCst);
        }
    }

    /// Take the elements that are `over` out: those at the front, or, with `all`, wherever they are.
    pub fn prune(&self, all: bool, over: impl Fn(&T) -> bool) {
        let _inside = self.enter();
        if self.pruning.swap(true, Ordering::SeqCst) {
            return;
        }
        let end = self.tail.load(Ordering::SeqCst);
        let mut before = self.head;
        while before != end {
            let at = unsafe { &(*before).next }.load(Ordering::SeqCst);
            if at == end {
                break;
            }
            let node = unsafe { &*at };
            if node.value.as_ref().is_some_and(|v| over(v)) {
                unsafe { &(*before).next }.store(node.next.load(Ordering::SeqCst), Ordering::SeqCst);
                self.len.fetch_sub(1, Ordering::Relaxed);
                let _ = self.retired.push(Retired(at));
            } else if all {
                before = at;
            } else {
                break;
            }
        }
        self.pruning.store(false, Ordering::SeqCst);
    }

    /// How many elements the list holds, those over and not taken out yet included.
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> Drop for Roster<T> {
    fn drop(&mut self) {
        let mut at = self.head;
        while !at.is_null() {
            let node = unsafe { Box::from_raw(at) };
            at = node.next.load(Ordering::Relaxed);
        }
    }
}

impl<T> fmt::Debug for Roster<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Roster").field("len", &self.len()).finish_non_exhaustive()
    }
}
