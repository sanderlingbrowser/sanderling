/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: frees large old parts of the layout trees on a thread of their own, so that a
//! page's scripts do not have to wait for it.

use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, PoisonError, TryLockError};
use std::thread;

use style::rule_tree::RuleTree;

/// Freeing less than this many boxes or fragments costs about as much as handing it over.
const MINIMUM_SIZE: usize = 64;

/// Held while something is being freed.
static BUSY: Mutex<()> = Mutex::new(());

static SENDER: LazyLock<Mutex<Option<Sender<Box<dyn Send>>>>> = LazyLock::new(|| {
    let (sender, receiver) = channel::<Box<dyn Send>>();
    let thread = thread::Builder::new()
        .name("LayoutDisposal".into())
        .spawn(move || {
            for garbage in receiver {
                let _busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
                drop(garbage);
            }
        });
    // Without the thread, everything is freed where it is.
    Mutex::new(thread.is_ok().then_some(sender))
});

/// Free `garbage`, which has about `size` boxes or fragments.
pub(crate) fn dispose<T: Send + 'static>(garbage: T, size: usize) {
    if size < MINIMUM_SIZE {
        return;
    }
    if let Some(sender) = &*SENDER.lock().unwrap_or_else(PoisonError::into_inner) {
        // If this fails, the garbage comes back in the error and is freed here.
        let _ = sender.send(Box::new(garbage));
    }
}

/// Collect unused rules, but only while nothing is being freed, because a [`RuleTree`] must not
/// be in use on another thread then. Skipped rules are collected after a later layout.
pub(crate) fn collect_unused_rules(rule_tree: &RuleTree) {
    // Sanderling: avoid acquiring the global `BUSY` mutex when the rule tree does not need GC.
    if !rule_tree.needs_gc() {
        return;
    }
    match BUSY.try_lock() {
        Ok(_guard) => rule_tree.maybe_gc(),
        Err(TryLockError::Poisoned(_guard)) => rule_tree.maybe_gc(),
        Err(TryLockError::WouldBlock) => {},
    }
}
