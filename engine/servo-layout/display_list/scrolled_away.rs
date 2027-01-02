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
//! The page itself is painted like this only until it has loaded and the thread has time: the top of
//! a very long one shows sooner then. After that it is painted as a whole, as people scroll it far
//! and fast, and the painter would have nothing to show for a moment.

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

/// The first nodes of a scroll tree are the viewport.
const VIEWPORT_NODES: usize = 2;

/// For each node of the scroll tree what is near enough to be painted, or `None` if everything is.
pub(super) fn near_parts(
    scroll_tree: &ScrollTree,
    is_page_whole: bool,
) -> Vec<Option<LayoutRect>> {
    let mut parts = vec![None; scroll_tree.nodes.len()];
    let whole = if is_page_whole { VIEWPORT_NODES } else { 0 };
    for (node, part) in scroll_tree.nodes.iter().zip(&mut parts).skip(whole) {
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
pub(crate) struct PaintedParts {
    parts: FxHashMap<ExternalScrollId, LayoutRect>,
    is_page_whole: bool,
}

impl PaintedParts {
    pub(super) fn new(
        scroll_tree: &ScrollTree,
        parts: &[Option<LayoutRect>],
        is_page_whole: bool,
    ) -> Self {
        let parts = scroll_tree
            .nodes
            .iter()
            .zip(parts)
            .filter_map(|(node, part)| Some((node.external_id()?, (*part)?)))
            .collect();
        Self {
            parts,
            is_page_whole,
        }
    }

    /// Whether a part of the page itself is missing.
    pub(crate) fn lack_some_of_page(&self, scroll_tree: &ScrollTree) -> bool {
        let mut viewport = scroll_tree.nodes.iter().take(VIEWPORT_NODES);
        viewport.any(|node| {
            node.external_id()
                .is_some_and(|id| self.parts.contains_key(&id))
        })
    }

    fn is_enough_for(&self, info: &ScrollableNodeInfo, offset: LayoutVector2D) -> bool {
        let Some(painted) = self.parts.get(&info.external_id) else {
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
        let whole = if self.is_page_whole { VIEWPORT_NODES } else { 0 };
        let info = scroll_tree.nodes.iter().skip(whole).find_map(|node| {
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
        self.parts.is_empty() ||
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
        assert_eq!(near_parts(&tree(8000., 0.), false), [None, None, None]);
        let parts = near_parts(&tree(50_000., 10_000.), true);
        assert_eq!(parts[..2], [None, None]);
        let part = parts[2].unwrap();
        assert_eq!((part.min.y, part.max.y), (6100., 14_700.));
    }

    #[test]
    fn of_a_page_that_loads_only_the_near_part_is_painted() {
        let long = tree(50_000., 0.);
        let parts = near_parts(&long, false);
        assert_eq!(parts[1].unwrap().max.y, 4700.);
        assert!(PaintedParts::new(&long, &parts, false).lack_some_of_page(&long));
        let parts = near_parts(&long, true);
        assert!(!PaintedParts::new(&long, &parts, true).lack_some_of_page(&long));
    }

    #[test]
    fn a_new_display_list_is_needed_before_the_painted_part_ends() {
        let old = tree(50_000., 10_000.);
        let painted = PaintedParts::new(&old, &near_parts(&old, true), true);
        assert!(painted.are_enough(&tree(50_000., 11_900.)));
        assert!(!painted.are_enough(&tree(50_000., 12_100.)));
        assert!(!painted.are_enough(&tree(50_000., 7_900.)));

        // Nothing comes before the start or after the end.
        let old = tree(50_000., 3_000.);
        let painted = PaintedParts::new(&old, &near_parts(&old, true), true);
        assert!(painted.are_enough(&tree(50_000., 0.)));
        let old = tree(50_000., 46_400.);
        let painted = PaintedParts::new(&old, &near_parts(&old, true), true);
        assert!(painted.are_enough(&tree(50_000., 49_400.)));
    }
}
