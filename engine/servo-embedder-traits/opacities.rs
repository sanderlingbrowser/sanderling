/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the opacity of elements that fade. A new value reaches the painter without a new
//! display list.

use std::sync::{LazyLock, Mutex, MutexGuard};

use rustc_hash::FxHashMap;
use servo_base::id::PipelineId;

use crate::painter_notes::{self, PainterNote};

type Values = FxHashMap<u64, f32>;

/// For each page the elements that its display list names, and how opaque they are now. Layout
/// writes this down here, and `painter_notes` passes it on if the painter is in another process.
static PAGES: LazyLock<Mutex<FxHashMap<PipelineId, Values>>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, FxHashMap<PipelineId, Values>> {
    PAGES.lock().unwrap_or_else(|error| error.into_inner())
}

/// Call this for each new display list of a page.
pub fn set(page: PipelineId, values: Values) {
    if values.is_empty() {
        remove(page);
    } else {
        painter_notes::pass_on(|| {
            PainterNote::SetOpacities(page, values.iter().map(|(key, value)| (*key, *value)).collect())
        });
        pages().insert(page, values);
    }
}

/// Changes the values if the display list of the page names all these elements. Returns whether it
/// does.
pub fn update(page: PipelineId, new_values: &[(u64, f32)]) -> bool {
    let mut pages = pages();
    let Some(values) = pages.get_mut(&page) else {
        return false;
    };
    if !new_values.iter().all(|(key, _)| values.contains_key(key)) {
        return false;
    }
    values.extend(new_values.iter().copied());
    painter_notes::pass_on(|| PainterNote::UpdateOpacities(page, new_values.to_vec()));
    true
}

/// Whether the display list of the page names this element.
pub fn is_named(page: PipelineId, key: u64) -> bool {
    pages()
        .get(&page)
        .is_some_and(|values| values.contains_key(&key))
}

pub fn remove(page: PipelineId) {
    if pages().remove(&page).is_some() {
        painter_notes::pass_on(|| PainterNote::RemoveOpacities(page));
    }
}

pub fn all() -> Vec<(u64, f32)> {
    pages()
        .values()
        .flat_map(|values| values.iter().map(|(key, value)| (*key, *value)))
        .collect()
}
