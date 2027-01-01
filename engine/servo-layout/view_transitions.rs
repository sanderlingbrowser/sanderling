/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: which parts of a page can take part in a view transition, and where they are.
//!
//! An element with a `view-transition-name` is a stacking context. While a transition runs, WebRender
//! paints these into pictures of their own (see `TransitionCaptures`), which the pseudo-elements in the
//! shadow tree of the root show. All the rest of it is in the script crate.
//!
//! <https://drafts.csswg.org/css-view-transitions-1/>

use euclid::{Point2D, Rect, Size2D};
use layout_api::TransitionCandidate;
use paint_api::display_list::ScrollTree;
use style::properties::{ComputedValues, LonghandId};
use style_traits::CSSPixel;
use webrender_api::units::{LayoutRect, LayoutTransform};

use crate::display_list::{StackingContext, StackingContextTree, ToWebRender};
use crate::fragment_tree::FragmentFlags;
use crate::style_ext::ComputedValuesExt;

/// What the group takes from the element.
const STYLES: [LonghandId; 6] = [
    LonghandId::MixBlendMode,
    LonghandId::BackdropFilter,
    LonghandId::WritingMode,
    LonghandId::Direction,
    LonghandId::TextOrientation,
    LonghandId::ColorScheme,
];

/// All elements with a name, in the order in which they are painted. An element in several parts is in
/// it several times.
pub(crate) fn candidates(tree: &StackingContextTree) -> Vec<TransitionCandidate> {
    let scroll_tree = &tree.paint_info.scroll_tree;
    let window = Rect::from_size(tree.paint_info.viewport_details.size.cast_unit());
    tree.boxes_with_transition_names()
        .into_iter()
        .filter_map(|(stacking_context, fragment)| {
            let tag = fragment.base.tag.as_ref()?;
            if !tag.pseudo_element_chain.is_empty() {
                return None;
            }
            let style = fragment.style();
            let ui = style.get_ui();
            let is_root = fragment.base.flags.contains(FragmentFlags::IS_ROOT_ELEMENT);
            let (size, transform, area) = if is_root {
                (window.size, LayoutTransform::identity(), window)
            } else {
                let border_box = fragment.border_rect().to_webrender();
                let origin = border_box.min + stacking_context.containing_block_origin.to_webrender().to_vector();
                let node = stacking_context.scroll_tree_node_id;
                let offset = scroll_tree.reference_frame_offset(node);
                let transform = scroll_tree
                    .cumulative_node_to_root_transform(node)
                    .to_transform()
                    .pre_translate((origin.to_vector() + offset.to_vector()).to_3d());
                let area = painted_area(scroll_tree, stacking_context)?
                    .translate(-origin.to_vector());
                (
                    border_box.size().cast_unit(),
                    transform,
                    near_window(area, &transform, window)
                        .to_rect()
                        .cast_unit(),
                )
            };
            Some(TransitionCandidate {
                node: tag.node,
                name: ui.view_transition_name.value.as_atom().clone(),
                scope: ui.view_transition_name.scope.shadow_order().number_of_trees(),
                classes: ui
                    .view_transition_class
                    .value
                    .iter()
                    .map(|class| class.0.clone())
                    .collect(),
                is_root,
                size,
                transform,
                area,
                styles: styles(&style),
            })
        })
        .collect()
}

fn styles(style: &ComputedValues) -> String {
    STYLES
        .iter()
        .map(|property| {
            let mut value = String::new();
            let _ = style.computed_or_resolved_value(*property, None, &mut value);
            format!("{}: {};", property.name(), value)
        })
        .collect()
}

/// What a stacking context paints to, in its spatial node. Those in it with a name are left out, as they
/// get a picture of their own.
fn painted_area(scroll_tree: &ScrollTree, stacking_context: &StackingContext) -> Option<LayoutRect> {
    let fragment = stacking_context.fragment()?;
    let mut area = fragment
        .painted_area_for_parent()
        .to_webrender()
        .translate(stacking_context.containing_block_origin.to_webrender().to_vector());
    let mut reach = 0.0_f32;
    for filter in fragment.style().get_effects().filter.0.iter() {
        use style::values::generics::effects::Filter;
        match filter {
            Filter::Blur(radius) => reach += radius.px() * 3.,
            Filter::DropShadow(shadow) => {
                reach += shadow.blur.px() * 3. +
                    shadow.horizontal.px().abs().max(shadow.vertical.px().abs())
            },
            _ => {},
        }
    }
    area = area.inflate(reach, reach);
    let node = stacking_context.scroll_tree_node_id;
    let to_root_origin = scroll_tree.reference_frame_offset(node).to_vector();
    for child in &stacking_context.children {
        if child
            .fragment()
            .is_some_and(|fragment| fragment.style().has_transition_name())
        {
            continue;
        }
        let Some(mut child_area) = painted_area(scroll_tree, child) else {
            continue;
        };
        let child_node = child.scroll_tree_node_id;
        if child_node != node {
            let offset = scroll_tree.reference_frame_offset(child_node).to_vector();
            let in_root = scroll_tree
                .cumulative_node_to_root_transform(child_node)
                .to_transform()
                .outer_transformed_box2d(&child_area.translate(offset));
            let Some(in_this) = scroll_tree
                .cumulative_root_to_node_transform(node)
                .zip(in_root)
                .and_then(|(transform, area)| transform.to_transform().outer_transformed_box2d(&area))
            else {
                continue;
            };
            child_area = in_this.translate(-to_root_origin);
        }
        area = area.union(&child_area);
    }
    Some(area)
}

/// Pictures of very large elements would take much memory, and their parts far away are never seen. So
/// these have only the part that is next to the window.
fn near_window(area: LayoutRect, transform: &LayoutTransform, window: Rect<f32, CSSPixel>) -> LayoutRect {
    let window: LayoutRect = window.to_box2d().cast_unit();
    let size = window.size();
    if area.width() <= size.width * 2. && area.height() <= size.height * 2. {
        return area.round_out();
    }
    let near = transform.inverse().and_then(|inverse| {
        inverse.outer_transformed_box2d(&window.inflate(size.width / 2., size.height / 2.))
    });
    let Some(near) = near else {
        return LayoutRect::from_size(Size2D::zero());
    };
    let part = |start: f32, end: f32, near_start: f32, near_end: f32| {
        let length = (near_end - near_start).min(end - start);
        let start = near_start.clamp(start, end - length);
        (start, start + length)
    };
    let (left, right) = part(area.min.x, area.max.x, near.min.x, near.max.x);
    let (top, bottom) = part(area.min.y, area.max.y, near.min.y, near.max.y);
    LayoutRect::new(Point2D::new(left, top), Point2D::new(right, bottom)).round_out()
}
