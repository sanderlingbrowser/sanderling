/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: which globals of this thread are isolated, and so may have shared memory.
//!
//! With shared memory a script can measure time so finely that it can read what else is in its
//! process. So only a page gets it that has kept others out of its process, with
//! `Cross-Origin-Opener-Policy` and `Cross-Origin-Embedder-Policy`. The network code in the
//! browser's process decides that. The frames of the same origin in the page get it too, and its
//! dedicated workers, but no others.

use std::cell::{Cell, RefCell};

use servo_url::{ImmutableOrigin, MutableOrigin};

thread_local! {
    static IS_FOR_ISOLATED: Cell<bool> = const { Cell::new(false) };
    static ISOLATED_FOR: RefCell<Option<ImmutableOrigin>> = const { RefCell::new(None) };
}

/// The process of this thread is only for pages of this origin and what has agreed to be with them.
/// Call this before the global of the page is made.
pub fn isolate_for(origin: ImmutableOrigin) {
    if origin.is_tuple() {
        ISOLATED_FOR.set(Some(origin));
    }
}

/// This thread has only worklets of an isolated page. Their own origins are like no other.
pub fn isolate_thread() {
    IS_FOR_ISOLATED.set(true);
}

/// The origin that this thread is isolated for. A thread that is started for a dedicated worker has
/// to be told.
pub fn isolated_for() -> Option<ImmutableOrigin> {
    ISOLATED_FOR.with_borrow(Clone::clone)
}

/// Whether a global of this origin is isolated.
pub fn is_isolated(origin: &MutableOrigin) -> bool {
    IS_FOR_ISOLATED.get() ||
        ISOLATED_FOR.with_borrow(|isolated| isolated.as_ref() == Some(origin.immutable()))
}
