/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: a frame of a page, such as an ad, that is replaced by another one in the same place
//! stays until the new one has something to show. Otherwise the place would go blank in between.

use std::time::Instant;

use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::id::{PipelineId, ScrollTreeNodeId};
use webrender_api::PipelineId as WebRenderPipelineId;
use webrender_api::units::LayoutRect;

use crate::webview_renderer::HOLDING_LIMIT;

/// The frames in a display list and where they are.
pub(crate) type Frames = FxHashMap<WebRenderPipelineId, (ScrollTreeNodeId, LayoutRect)>;

struct HeldFrame {
    pipeline_id: PipelineId,
    since: Instant,
}

#[derive(Default)]
pub(crate) struct HeldFrames {
    /// The frames that show, by those that have taken their places.
    held: FxHashMap<PipelineId, HeldFrame>,
    /// Pages that have closed but may still show, with the frames in them. WebRender still has to
    /// forget these.
    exited: FxHashMap<PipelineId, Vec<PipelineId>>,
}

impl HeldFrames {
    pub(crate) fn hold(&mut self, old: PipelineId, new: PipelineId) {
        self.held.insert(
            new,
            HeldFrame {
                pipeline_id: old,
                since: Instant::now(),
            },
        );
    }

    /// Call this when a frame can show itself or has closed.
    pub(crate) fn let_go_for(&mut self, new: PipelineId) {
        self.held.remove(&new);
    }

    /// Lets go of what has been held for too long. Returns the frames that took their places.
    pub(crate) fn let_go_of_old(&mut self) -> Vec<PipelineId> {
        self.held
            .extract_if(|_, held| held.since.elapsed() >= HOLDING_LIMIT)
            .map(|(new, _)| new)
            .collect()
    }

    pub(crate) fn has_exited(&self, pipeline_id: PipelineId) -> bool {
        self.exited.contains_key(&pipeline_id)
    }

    pub(crate) fn note_exit(&mut self, pipeline_id: PipelineId, frames: &Frames) {
        self.let_go_for(pipeline_id);
        let frames = frames.keys().map(|frame| (*frame).into()).collect();
        self.exited.insert(pipeline_id, frames);
    }

    /// The closed pages that do not show any more. `shown` are those that other pages show.
    pub(crate) fn take_unshown(&mut self, shown: &FxHashSet<PipelineId>) -> Vec<PipelineId> {
        let mut unshown = Vec::new();
        loop {
            let is_shown = |pipeline_id: &PipelineId| {
                shown.contains(pipeline_id) ||
                    self.held.values().any(|held| held.pipeline_id == *pipeline_id) ||
                    self.exited
                        .values()
                        .any(|frames| frames.contains(pipeline_id))
            };
            let found: Vec<_> = self
                .exited
                .keys()
                .copied()
                .filter(|pipeline_id| !is_shown(pipeline_id))
                .collect();
            if found.is_empty() {
                return unshown;
            }
            // The frames in these may not show any more either.
            for pipeline_id in &found {
                self.exited.remove(pipeline_id);
            }
            unshown.extend(found);
        }
    }

    pub(crate) fn is_waiting_to_forget(&self) -> bool {
        !self.exited.is_empty()
    }

    /// Takes all the closed pages, whether they show or not.
    pub(crate) fn take_exited(&mut self) -> Vec<PipelineId> {
        self.held.clear();
        self.exited.drain().map(|(pipeline_id, _)| pipeline_id).collect()
    }
}

/// Pairs of frames, an old and a new one, where the new one has taken the place of the old one.
pub(crate) fn find_replaced(old: &Frames, new: &Frames) -> Vec<(PipelineId, PipelineId)> {
    let mut gone: Vec<_> = old.iter().filter(|(id, _)| !new.contains_key(id)).collect();
    if gone.is_empty() {
        return Vec::new();
    }
    new.iter()
        .filter(|(id, (_, area))| !old.contains_key(id) && !area.is_empty())
        .filter_map(|(new_id, (_, area))| {
            let index = gone.iter().position(|(_, (_, old_area))| old_area == area)?;
            let (old_id, _) = gone.swap_remove(index);
            Some(((*old_id).into(), (*new_id).into()))
        })
        .collect()
}
