/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: where elements are that move with `transform`. A new place reaches the painter
//! without a new display list, as `opacities` do.

use std::sync::{LazyLock, Mutex, MutexGuard};

use rustc_hash::FxHashMap;
use servo_base::id::PipelineId;
use webrender_api::PipelineId as WebRenderPipelineId;
use webrender_api::units::{LayoutTransform, LayoutVector3D};

use crate::painter_notes::{self, PainterNote};

/// For each page the transforms that its display list names, and what they are now.
type Pages = FxHashMap<PipelineId, FxHashMap<u64, LayoutTransform>>;

static PAGES: LazyLock<Mutex<Pages>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, Pages> {
    PAGES.lock().unwrap_or_else(|error| error.into_inner())
}

const NODE_BITS: u32 = 20;
const PAGE_BITS: u32 = 21;
const NAMESPACE_BITS: u32 = 21;

/// Names that the painter gives itself do not have this bit.
const OURS: u64 = 1 << 63;

/// The name is for a transform that only moves and scales in the plane, always. The painter ends
/// the browser if it gets another one where it was told so. As the name is a different one, that
/// cannot happen with a display list that is about to be replaced, either.
const SIMPLE: u64 = 1 << 62;

/// The name of a transform in display lists: which node of the page's scroll tree it belongs to.
/// There is none if the numbers are too large, which takes very many pages or nodes.
pub fn key(page: PipelineId, node: usize, is_simple: bool) -> Option<u64> {
    let WebRenderPipelineId(namespace, index) = page.into();
    let (namespace, index, node) = (u64::from(namespace), u64::from(index), node as u64);
    if namespace >> NAMESPACE_BITS != 0 || index >> PAGE_BITS != 0 || node >> NODE_BITS != 0 {
        return None;
    }
    let simple = if is_simple { SIMPLE } else { 0 };
    Some(OURS | simple | namespace << (PAGE_BITS + NODE_BITS) | index << NODE_BITS | node)
}

/// The name for something of a scroll bar of the page. These count down from the last node, and no
/// page has that many of both.
pub fn scroll_bar_key(page: PipelineId, index: usize) -> Option<u64> {
    let node = ((1_usize << NODE_BITS) - 1).checked_sub(index)?;
    key(page, node, true)
}

/// Whether the transform only moves and scales in the plane. Stricter than what the painter asks for.
pub fn is_plain(value: &LayoutTransform) -> bool {
    let plain = LayoutTransform::scale(value.m11, value.m22, 1.0)
        .then_translate(LayoutVector3D::new(value.m41, value.m42, 0.0));
    *value == plain
}

/// Whether the page may use this name, and the value is one for it. Values can come from a page
/// process that is not to be trusted.
fn is_valid(page: PipelineId, name: u64, value: &LayoutTransform) -> bool {
    let is_simple = name & SIMPLE != 0;
    let node = name & ((1 << NODE_BITS) - 1);
    key(page, node as usize, is_simple) == Some(name) &&
        value.to_array().iter().all(|number| number.is_finite()) &&
        (!is_simple || is_plain(value))
}

/// Call this for each new display list of a page.
pub fn set(page: PipelineId, values: Vec<(u64, LayoutTransform)>) {
    let is_valid = |(name, value): &(u64, LayoutTransform)| is_valid(page, *name, value);
    if values.is_empty() || !values.iter().all(is_valid) {
        remove(page);
    } else {
        painter_notes::pass_on(|| PainterNote::SetTransforms(page, values.clone()));
        pages().insert(page, values.into_iter().collect());
    }
}

/// Changes the values if the display list of the page names all of them. Returns whether it does.
pub fn update(page: PipelineId, new_values: &[(u64, LayoutTransform)]) -> bool {
    let mut pages = pages();
    let Some(values) = pages.get_mut(&page) else {
        return false;
    };
    if !new_values
        .iter()
        .all(|(key, value)| values.contains_key(key) && is_valid(page, *key, value))
    {
        return false;
    }
    values.extend(new_values.iter().copied());
    painter_notes::pass_on(|| PainterNote::UpdateTransforms(page, new_values.to_vec()));
    true
}

pub fn remove(page: PipelineId) {
    if pages().remove(&page).is_some() {
        painter_notes::pass_on(|| PainterNote::RemoveTransforms(page));
    }
}

pub fn all() -> Vec<(u64, LayoutTransform)> {
    pages()
        .values()
        .flat_map(|values| values.iter().map(|(key, value)| (*key, *value)))
        .collect()
}
