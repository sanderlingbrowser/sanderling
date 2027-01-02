/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: elements that move with `transform` without a new display list for each step.
//!
//! Servo describes the whole page to the painter again for every step of such an animation. Here
//! layout looks at the new [`StackingContextTree`]: if it differs from the one before only in
//! transforms, the painter gets just these. As in [`crate::fades`], the first step still needs a
//! display list, which gives names to the transforms that change.

use embedder_traits::transforms;
use paint_api::display_list::{ScrollTree, SpatialTreeNodeInfo};
use rustc_hash::FxHashMap;
use servo_base::id::PipelineId;
use webrender_api::units::LayoutTransform;
use webrender_api::{PropertyBinding, PropertyBindingKey, ReferenceFrameKind};

use crate::display_list::StackingContextTree;

/// More than this seldom move at the same time, so most of them are done.
const MOST_NAMES: usize = 4096;

/// A node of the scroll tree and its new transform.
pub(crate) type Move = (usize, LayoutTransform);

/// The transforms that the next display list names, by their nodes in the scroll tree. If the nodes
/// change their numbers, some names are of no use, but not wrong. The value says whether the
/// transform has only moved the element and changed its size so far, which the painter can draw
/// faster than one that turns.
#[derive(Default)]
pub(crate) struct MovingNodes(FxHashMap<usize, bool>);

impl MovingNodes {
    /// Whether the current display list allows for these transforms. If not, the next one will.
    pub(crate) fn allow(&mut self, moves: &[Move]) -> bool {
        let mut is_allowed = true;
        for (node, transform) in moves {
            let is_simple = transforms::is_plain(transform);
            match self.0.get_mut(node) {
                Some(was_simple) if *was_simple && !is_simple => {
                    *was_simple = false;
                    is_allowed = false;
                },
                Some(_) => {},
                None => {
                    self.0.insert(*node, is_simple);
                    is_allowed = false;
                },
            }
        }
        is_allowed
    }

    /// Call this before a new display list.
    pub(crate) fn forget_if_too_many(&mut self) {
        if self.0.len() > MOST_NAMES {
            self.0.clear();
        }
    }

    fn is_simple(&self, node: usize, transform: &LayoutTransform) -> bool {
        self.0.get(&node).copied().unwrap_or_default() && transforms::is_plain(transform)
    }

    /// The name of the transform of a node, if it has one.
    pub(crate) fn key(
        &self,
        page: PipelineId,
        node: usize,
        transform: &LayoutTransform,
    ) -> Option<u64> {
        if !self.0.contains_key(&node) {
            return None;
        }
        transforms::key(page, node, self.is_simple(node, transform))
    }

    /// How the display list describes the transform of a node.
    pub(crate) fn describe(
        &self,
        page: PipelineId,
        node: usize,
        transform: LayoutTransform,
        kind: ReferenceFrameKind,
    ) -> (PropertyBinding<LayoutTransform>, ReferenceFrameKind) {
        let (Some(key), ReferenceFrameKind::Transform { .. }) =
            (self.key(page, node, &transform), &kind)
        else {
            return (transform.into(), kind);
        };
        let kind = ReferenceFrameKind::Transform {
            is_2d_scale_translation: self.is_simple(node, &transform),
            should_snap: false,
            paired_with_perspective: false,
        };
        let binding = PropertyBinding::Binding(PropertyBindingKey::new(key), transform);
        (binding, kind)
    }

    /// The names in the display list for this tree, with their values.
    pub(crate) fn values(
        &self,
        page: PipelineId,
        scroll_tree: &ScrollTree,
    ) -> Vec<(u64, LayoutTransform)> {
        self.0
            .keys()
            .filter_map(|index| {
                let node = scroll_tree.nodes.get(*index)?;
                let SpatialTreeNodeInfo::ReferenceFrame(info) = &node.info else {
                    return None;
                };
                let transform = *info.transform.to_transform();
                Some((self.key(page, *index, &transform)?, transform))
            })
            .collect()
    }
}

/// What moves between two trees that are otherwise the same. Without this there are other
/// differences.
pub(crate) fn find(old: &StackingContextTree, new: &StackingContextTree) -> Option<Vec<Move>> {
    let (old_nodes, new_nodes) = (
        &old.paint_info.scroll_tree.nodes,
        &new.paint_info.scroll_tree.nodes,
    );
    let (old_clips, new_clips) = (&old.clip_store.clips, &new.clip_store.clips);
    if old_nodes.len() != new_nodes.len() ||
        old_clips.len() != new_clips.len() ||
        old.hidden_at != new.hidden_at ||
        !old_clips
            .iter()
            .zip(new_clips)
            .all(|(old, new)| old.is_same(new))
    {
        return None;
    }
    let mut moves = Vec::new();
    for (index, (old, new)) in old_nodes.iter().zip(new_nodes).enumerate() {
        if old.parent != new.parent {
            return None;
        }
        let is_same = match (&old.info, &new.info) {
            (
                SpatialTreeNodeInfo::ReferenceFrame(old),
                SpatialTreeNodeInfo::ReferenceFrame(new),
            ) => {
                let transform = *new.transform.to_transform();
                if *old.transform.to_transform() != transform {
                    moves.push((index, transform));
                }
                old.origin == new.origin &&
                    old.frame_origin_for_query == new.frame_origin_for_query &&
                    old.transform_style == new.transform_style &&
                    old.kind == new.kind
            },
            (SpatialTreeNodeInfo::Scroll(old), SpatialTreeNodeInfo::Scroll(new)) => {
                old.external_id == new.external_id &&
                    old.content_rect == new.content_rect &&
                    old.clip_rect == new.clip_rect &&
                    old.scroll_sensitivity == new.scroll_sensitivity &&
                    old.touch_action == new.touch_action
            },
            (SpatialTreeNodeInfo::Sticky(old), SpatialTreeNodeInfo::Sticky(new)) => {
                old.frame_rect == new.frame_rect &&
                    old.margins == new.margins &&
                    old.vertical_offset_bounds == new.vertical_offset_bounds &&
                    old.horizontal_offset_bounds == new.horizontal_offset_bounds
            },
            _ => false,
        };
        if !is_same {
            return None;
        }
    }
    Some(moves)
}
