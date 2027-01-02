/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the scroll bars of a page and of what scrolls in it.
//!
//! Layout puts them into the display list, so that they lie in the right order between the other
//! things. It gives names to the place of each thumb and to the colors. The painter fills them in,
//! so scrolling and pointing at a bar need no new display list. The bars lie on top of the page and
//! take no room in it.

use embedder_traits::transforms::scroll_bar_key;
use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::id::{PipelineId, ScrollTreeNodeId};
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutTransform, LayoutVector2D};
use webrender_api::{ColorF, PropertyBindingKey};

use crate::display_list::{ScrollTree, ScrollableNodeInfo, SpatialTreeNodeInfo};

/// What the mouse does with a bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BarState {
    #[default]
    Resting,
    Hovered,
    Pressed,
}

/// The color of a part of a bar in each [`BarState`].
pub type PartColors = [ColorF; 3];

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct ScrollBar {
    /// What it scrolls.
    pub scroll_node: ScrollTreeNodeId,
    pub is_vertical: bool,
    /// Where the mouse finds it. Like the other places, this is in the coordinates of the parent of
    /// [`Self::scroll_node`], as the bar does not scroll with it.
    pub area: LayoutRect,
    /// The part that the thumb moves in, along the bar.
    pub track_start: f32,
    pub track_length: f32,
    pub thumb_length: f32,
    #[ignore_malloc_size_of = "Small"]
    pub colors: Vec<PartColors>,
    /// How many colors the bars before it have.
    pub first_color: usize,
}

/// The name for the place of the thumb of the bar with this number.
pub fn thumb_key(page: PipelineId, bar: usize) -> Option<PropertyBindingKey<LayoutTransform>> {
    scroll_bar_key(page, bar).map(PropertyBindingKey::new)
}

/// The name for the color with this number, counted through all bars of the page.
pub fn color_key(page: PipelineId, color: usize) -> Option<PropertyBindingKey<ColorF>> {
    scroll_bar_key(page, color).map(PropertyBindingKey::new)
}

impl ScrollBar {
    fn scrolled<'a>(&self, tree: &'a ScrollTree) -> Option<&'a ScrollableNodeInfo> {
        // The page may be in a process that is not to be trusted, so the node may not exist.
        match &tree.nodes.get(self.scroll_node.index)?.info {
            SpatialTreeNodeInfo::Scroll(info) => Some(info),
            _ => None,
        }
    }

    fn along(&self, vector: LayoutVector2D) -> f32 {
        if self.is_vertical { vector.y } else { vector.x }
    }

    /// The smallest and the largest offset along the bar.
    fn range(&self, info: &ScrollableNodeInfo) -> (f32, f32) {
        let (min, max) = ScrollableNodeInfo::scroll_range_of(&info.content_rect, &info.clip_rect);
        (self.along(min), self.along(max))
    }

    fn room(&self) -> f32 {
        (self.track_length - self.thumb_length).max(0.0)
    }

    /// How far the thumb is from the start of its track.
    pub fn thumb_place(&self, tree: &ScrollTree) -> f32 {
        let Some(info) = self.scrolled(tree) else {
            return 0.0;
        };
        let (min, max) = self.range(info);
        let place = (self.along(info.offset) - min) / (max - min) * self.room();
        if place.is_finite() {
            place.clamp(0.0, self.room())
        } else {
            0.0
        }
    }

    pub fn thumb_transform(&self, tree: &ScrollTree) -> LayoutTransform {
        let place = self.thumb_place(tree);
        let (x, y) = if self.is_vertical {
            (0.0, place)
        } else {
            (place, 0.0)
        };
        LayoutTransform::translation(x, y, 0.0)
    }

    /// The offset to scroll to so that the thumb is this far from the start of its track.
    pub fn offset_for_place(&self, tree: &ScrollTree, place: f32) -> Option<LayoutVector2D> {
        let info = self.scrolled(tree)?;
        let (min, max) = self.range(info);
        let offset = min + (place / self.room()).clamp(0.0, 1.0) * (max - min);
        if !offset.is_finite() {
            return None;
        }
        Some(if self.is_vertical {
            LayoutVector2D::new(info.offset.x, offset)
        } else {
            LayoutVector2D::new(offset, info.offset.y)
        })
    }

    /// How far a click beside the thumb scrolls. A little of what was shown stays, as in Chromium.
    pub fn page_step(&self, tree: &ScrollTree) -> Option<f32> {
        let info = self.scrolled(tree)?;
        let shown = self.along(info.clip_rect.size().to_vector());
        Some((shown * 0.875).max(1.0))
    }

    /// Where along the bar a point of the page's viewport is.
    pub fn place_of(&self, tree: &ScrollTree, point: LayoutPoint) -> Option<f32> {
        let parent = tree.nodes.get(self.scroll_node.index)?.parent?;
        let point = tree
            .cumulative_root_to_node_transform(parent)?
            .project_point2d(point)?;
        Some(self.along(point.to_vector()))
    }
}

#[cfg(test)]
mod tests {
    use euclid::{Box2D, Point2D};
    use webrender_api::{ExternalScrollId, PipelineId};

    use super::*;
    use crate::display_list::{AxesScrollSensitivity, ScrollType, TouchAction};

    fn bar_and_tree(content: (f32, f32), offset: f32) -> (ScrollBar, ScrollTree) {
        let rect = |start, end| Box2D::new(Point2D::new(start, 0.), Point2D::new(end, 50.));
        let mut tree = ScrollTree::default();
        let scroll_node = tree.add_scroll_tree_node(
            None,
            SpatialTreeNodeInfo::Scroll(ScrollableNodeInfo {
                external_id: ExternalScrollId(1, PipelineId(1, 1)),
                content_rect: rect(content.0, content.1),
                clip_rect: rect(0., 100.),
                scroll_sensitivity: AxesScrollSensitivity {
                    x: ScrollType::InputEvents,
                    y: ScrollType::InputEvents,
                },
                touch_action: TouchAction::Auto,
                keeps_scrolling: (false, false),
                offset: LayoutVector2D::new(offset, 0.),
                adjusted: 0.,
                offset_changed: Default::default(),
            }),
        );
        let bar = ScrollBar {
            scroll_node,
            is_vertical: false,
            area: rect(0., 100.),
            track_start: 0.,
            track_length: 100.,
            thumb_length: 25.,
            colors: vec![],
            first_color: 0,
        };
        (bar, tree)
    }

    #[test]
    fn the_thumb_goes_from_one_end_to_the_other() {
        for (offset, place) in [(0., 0.), (150., 37.5), (300., 75.)] {
            let (bar, tree) = bar_and_tree((0., 400.), offset);
            assert_eq!(bar.thumb_place(&tree), place);
            assert_eq!(bar.offset_for_place(&tree, place).unwrap().x, offset);
        }
        // Text from right to left starts at the right and scrolls to negative offsets.
        for (offset, place) in [(-300., 0.), (0., 75.)] {
            let (bar, tree) = bar_and_tree((-300., 100.), offset);
            assert_eq!(bar.thumb_place(&tree), place);
            assert_eq!(bar.offset_for_place(&tree, place).unwrap().x, offset);
        }
    }

    #[test]
    fn nonsense_from_a_page_does_no_harm() {
        let (mut bar, tree) = bar_and_tree((0., 400.), 10.);
        bar.thumb_length = f32::NAN;
        assert_eq!(bar.thumb_place(&tree), 0.);
        bar.track_length = f32::NAN;
        assert!(bar.thumb_place(&tree).is_finite());
        bar.offset_for_place(&tree, 3.);
        bar.scroll_node.index = 7;
        assert_eq!(bar.thumb_place(&tree), 0.);
        assert_eq!(bar.offset_for_place(&tree, 3.), None);
        assert_eq!(bar.page_step(&tree), None);
    }
}
