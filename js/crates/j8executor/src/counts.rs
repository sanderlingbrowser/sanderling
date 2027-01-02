//! What this process ran, for measurements. They stay in the process unless the embedder asks for them.

use core::sync::atomic::{AtomicU64, Ordering};

/// Functions of scripts that ran at least once.
pub static RAN: AtomicU64 = AtomicU64::new(0);
/// Functions that got machine code from a [`Shelf`](crate::Shelf), and those that then went on in it.
pub static FOUND: AtomicU64 = AtomicU64::new(0);
pub static FOUND_USED: AtomicU64 = AtomicU64::new(0);
/// Functions that got machine code made in this process, each version counted.
pub static MADE_USED: AtomicU64 = AtomicU64::new(0);
/// What ran when it was looked, every some thousand steps: the interpreter, machine code made here, and machine code from a shelf.
pub static SEEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn add(to: &AtomicU64) {
    to.fetch_add(1, Ordering::Relaxed);
}
