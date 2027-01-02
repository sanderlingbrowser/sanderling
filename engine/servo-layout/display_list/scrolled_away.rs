/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: leaves out of the display list what is scrolled far away.
//!
//! The painter scrolls by itself, so a display list has to hold more than what can be seen. Servo
//! puts in everything. A long conversation beside a text box is then painted again as a whole for
//! each letter that is typed. Here, elements with very much to scroll only get what is near the
//! part that is shown, and a new display list follows before that runs out. Chromium does the
//! same, with the same distance.
//!
//! This is not done for the page itself, only for elements that scroll in it.

use paint_api::display_list::{ScrollTree, ScrollableNodeInfo, SpatialTreeNodeInfo};
use rustc_hash::FxHashMap;
use webrender_api::ExternalScrollId;
use webrender_api::units::{LayoutRect, LayoutVector2D};

/// How far beyond the shown part things are painted, in CSS pixels.
const PAINTED: f32 = 4000.;
/// If less than this is left beyond the shown part, it is time for a new display list.
const LEFT: f32 = 2000.;

/// The part of what is in a scrolling element that is shown with this offset.
fn shown_part(info: &ScrollableNodeInfo, offset: LayoutVector2D) -> LayoutRect {
    info.clip_rect.translate(offset)
}

/// Whether an element has so much to scroll that it isn't painted as a whole.
fn is_long(info: &ScrollableNodeInfo) -> bool {
    let hidden = info.content_rect.size() - info.clip_rect.size();
    hidden.width > 2. * PAINTED || hidden.height > 2. * PAINTED
}

/// For each node of the scroll tree what is near enough to be painted, or `None` if everything is.
pub(super) fn near_parts(scroll_tree: &ScrollTree) -> Vec<Option<LayoutRect>> {
    let mut parts = vec![None; scroll_tree.nodes.len()];
    // The first two are the viewport.
    for (node, part) in scroll_tree.nodes.iter().zip(&mut parts).skip(2) {
        let SpatialTreeNodeInfo::Scroll(info) = &node.info else {
            continue;
        };
        if is_long(info) {
            *part = Some(shown_part(info, info.offset).inflate(PAINTED, PAINTED));
        }
    }
    parts
}

/// What the current display list has of the elements that are not in it as a whole.
#[derive(Default)]
pub(crate) struct PaintedParts(FxHashMap<ExternalScrollId, LayoutRect>);

impl PaintedParts {
    pub(super) fn new(scroll_tree: &ScrollTree, parts: &[Option<LayoutRect>]) -> Self {
        Self(
            scroll_tree
                .nodes
                .iter()
                .zip(parts)
                .filter_map(|(node, part)| Some((node.external_id()?, (*part)?)))
                .collect(),
        )
    }

    fn is_enough_for(&self, info: &ScrollableNodeInfo, offset: LayoutVector2D) -> bool {
        let Some(painted) = self.0.get(&info.external_id) else {
            return true;
        };
        let needed = shown_part(info, offset).inflate(LEFT, LEFT);
        // There is nothing to paint beyond the content.
        needed
            .intersection(&info.content_rect)
            .is_none_or(|needed| painted.contains_box(&needed))
    }

    /// Whether something can be scrolled to `offset` without a new display list. This is also
    /// `false` if one is due anyway, and has to know of the offset to have the right things.
    pub(crate) fn are_enough_for_scroll(
        &self,
        scroll_tree: &ScrollTree,
        id: ExternalScrollId,
        offset: LayoutVector2D,
        is_new_display_list_due: bool,
    ) -> bool {
        let info = scroll_tree.nodes.iter().skip(2).find_map(|node| {
            let SpatialTreeNodeInfo::Scroll(info) = &node.info else {
                return None;
            };
            (info.external_id == id).then_some(info)
        });
        info.is_none_or(|info| {
            if is_new_display_list_due {
                return !is_long(info);
            }
            let (min, max) =
                ScrollableNodeInfo::scroll_range_of(&info.content_rect, &info.clip_rect);
            self.is_enough_for(info, offset.clamp(min, max))
        })
    }

    /// Whether the display list still has enough around all that is shown.
    pub(crate) fn are_enough(&self, scroll_tree: &ScrollTree) -> bool {
        self.0.is_empty() ||
            scroll_tree.nodes.iter().all(|node| match &node.info {
                SpatialTreeNodeInfo::Scroll(info) => self.is_enough_for(info, info.offset),
                _ => true,
            })
    }
}

#[cfg(test)]
mod tests {
    use euclid::{Box2D, Point2D};
    use paint_api::display_list::{AxesScrollSensitivity, ScrollType};
    use style::values::specified::TouchAction;
    use webrender_api::PipelineId;

    use super::*;

    fn tree(height: f32, offset: f32) -> ScrollTree {
        let mut tree = ScrollTree::default();
        let rect = |height| Box2D::new(Point2D::new(0., 100.), Point2D::new(400., 100. + height));
        for id in 0..3 {
            tree.add_scroll_tree_node(
                None,
                SpatialTreeNodeInfo::Scroll(ScrollableNodeInfo {
                    external_id: ExternalScrollId(id, PipelineId(1, 1)),
                    content_rect: rect(height),
                    clip_rect: rect(600.),
                    scroll_sensitivity: AxesScrollSensitivity {
                        x: ScrollType::Script,
                        y: ScrollType::Script,
                    },
                    touch_action: TouchAction::auto().into(),
                    keeps_scrolling: (false, false),
                    offset: LayoutVector2D::new(0., offset),
                    adjusted: 0.,
                    offset_changed: Default::default(),
                }),
            );
        }
        tree
    }

    #[test]
    fn short_things_and_the_viewport_are_painted_as_a_whole() {
        assert_eq!(near_parts(&tree(8000., 0.)), [None, None, None]);
        let parts = near_parts(&tree(50_000., 10_000.));
        assert_eq!(parts[..2], [None, None]);
        let part = parts[2].unwrap();
        assert_eq!((part.min.y, part.max.y), (6100., 14_700.));
    }

    #[test]
    fn a_new_display_list_is_needed_before_the_painted_part_ends() {
        let old = tree(50_000., 10_000.);
        let painted = PaintedParts::new(&old, &near_parts(&old));
        assert!(painted.are_enough(&tree(50_000., 11_900.)));
        assert!(!painted.are_enough(&tree(50_000., 12_100.)));
        assert!(!painted.are_enough(&tree(50_000., 7_900.)));

        // Nothing comes before the start or after the end.
        let old = tree(50_000., 3_000.);
        let painted = PaintedParts::new(&old, &near_parts(&old));
        assert!(painted.are_enough(&tree(50_000., 0.)));
        let old = tree(50_000., 46_400.);
        let painted = PaintedParts::new(&old, &near_parts(&old));
        assert!(painted.are_enough(&tree(50_000., 49_400.)));
    }
}
