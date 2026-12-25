/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: which pages have to see the mouse wheel before it scrolls. All others scroll right
//! away, however busy their scripts are.

use std::sync::{LazyLock, Mutex, MutexGuard};

use rustc_hash::FxHashSet;
use servo_base::id::PipelineId;

use crate::painter_notes::{self, PainterNote};

/// Pages with a listener that can keep the wheel from scrolling. Script writes this down here, and
/// `painter_notes` passes it on if the painter is in another process. A page stays here until it
/// closes, even if it removes the listener.
static PAGES: LazyLock<Mutex<FxHashSet<PipelineId>>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, FxHashSet<PipelineId>> {
    PAGES.lock().unwrap_or_else(|error| error.into_inner())
}

pub fn add(page: PipelineId) {
    if pages().insert(page) {
        painter_notes::pass_on(|| PainterNote::BlockingWheel(page));
    }
}

pub fn remove(page: PipelineId) {
    pages().remove(&page);
}

pub fn contains(page: PipelineId) -> bool {
    pages().contains(&page)
}
