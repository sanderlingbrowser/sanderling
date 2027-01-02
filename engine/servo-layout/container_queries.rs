/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: container queries, which make styles depend on the size of an ancestor.
//!
//! That size is only known after a layout, and layout needs styles. So a reflow computes styles
//! with the sizes of the latest layout. If the new layout has given a container another size, the
//! styles that depend on it are computed again, and there is another layout. This ends, because the
//! size of a container never depends on what is in it.
//!
//! What is in a new container gets no styles before its first layout. They would be wrong, and
//! transitions would then start from them.

#![expect(unsafe_code)]

use euclid::default::Size2D;
use layout_api::{ContainerSize, DangerousStyleElement, LayoutElement, LayoutNode};
use script::layout_dom::{ServoLayoutElement, ServoLayoutNode};
use style::computed_value_flags::ComputedValueFlags;
use style::dom::{NodeInfo, TElement, TNode};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::ComputedValues;
use style::values::computed::ContainerType;

use crate::dom::NodeExt;
use crate::has_selector::mark_way_to;

/// Whether the children of an element that got its style just now have to wait for a layout.
pub(crate) fn has_to_await_layout<'dom, E>(element: E, style: &ComputedValues) -> bool
where
    E: DangerousStyleElement<'dom>,
{
    if style.used_container_type().is_empty() {
        return false;
    }
    let layout_element = element.layout_element();
    let Some(data) = layout_element
        .style_data()
        .map(|data| &data.container_query)
    else {
        return false;
    };
    match data.size() {
        ContainerSize::Known(_) => return false,
        ContainerSize::Awaited => return true,
        ContainerSize::Unknown => {},
    }
    let mut has_children = false;
    for child in element
        .traversal_children()
        .filter_map(|child| child.as_element())
    {
        if child.has_data() {
            // The element is no new one, and it only now became a container.
            return false;
        }
        has_children = true;
    }
    if has_children {
        data.set_size(ContainerSize::Awaited);
    }
    has_children
}

/// Notes for the ancestors of a container that there is one inside, see [`note_sizes`]. This is
/// called for each element that gets a style, and so also when one has been moved elsewhere with
/// containers in it. It is called while several threads compute styles, but always after the
/// ancestors have got theirs.
pub(crate) fn note_containers<'dom, E>(element: E, style: Option<&ComputedValues>)
where
    E: DangerousStyleElement<'dom>,
{
    let is_container = style.is_some_and(|style| !style.used_container_type().is_empty());
    let is_noted = element.layout_element().style_data().is_some_and(|data| {
        data.container_query.has_containers_inside() ||
            data.container_query.size() != ContainerSize::Unknown
    });
    if !is_container && !is_noted {
        return;
    }
    let mut ancestor = element.traversal_parent();
    while let Some(element) = ancestor {
        let was_noted = element
            .layout_element()
            .style_data()
            .is_some_and(|data| data.container_query.set_has_containers_inside());
        if was_noted {
            break;
        }
        ancestor = element.traversal_parent();
    }
}

/// Whether the children of a node have no styles yet, as they wait for a layout, or as they are
/// skipped.
pub(crate) fn children_await_layout(node: ServoLayoutNode<'_>) -> bool {
    node.as_element()
        .and_then(|element| element.style_data())
        .is_some_and(|data| {
            data.container_query.size() == ContainerSize::Awaited || data.skipping.leaves_out()
        })
}

/// The size that queries see. The box of the element may be missing.
fn size_in_layout(node: ServoLayoutNode<'_>, container_type: ContainerType) -> ContainerSize {
    let size = node
        .with_layout_box_base(|base| {
            let fragments = base.fragments();
            let fragment = fragments.first()?.retrieve_box_fragment()?;
            Some(fragment.content_rect().size)
        })
        .flatten();
    ContainerSize::Known(Size2D::new(
        size.map(|size| size.width),
        size.filter(|_| container_type.intersects(ContainerType::SIZE))
            .map(|size| size.height),
    ))
}

/// Notes the sizes of all containers after a layout. Returns whether styles depend on those that
/// have changed. The elements then have hints, and a traversal from `root` gets to them. With
/// `only_new`, this leaves out the containers that were in a layout before.
///
/// Editors ask for sizes many times for each key that is pressed, and each time there was a layout.
/// So this only goes to the containers and to what is in those that have changed.
pub(crate) fn note_sizes(root: ServoLayoutElement<'_>, only_new: bool) -> bool {
    let mut has_affected = false;
    let mut nodes = vec![(root.as_node(), false)];
    while let Some((node, is_in_changed)) = nodes.pop() {
        let Some(element) = node.as_element() else {
            continue;
        };
        let Some(style_data) = element.style_data() else {
            continue;
        };
        let data = &style_data.container_query;
        let mut element_data = style_data.element_data.borrow_mut();
        let Some(style) = element_data.styles.get_primary() else {
            continue;
        };
        if style.get_box().display.is_none() {
            data.set_size(ContainerSize::Unknown);
            continue;
        }

        let mut is_affected = is_in_changed;
        let container_type = style.used_container_type();
        let old_size = data.size();
        if container_type.is_empty() {
            if old_size != ContainerSize::Unknown {
                // The box is gone, or is of another kind now.
                data.set_size(ContainerSize::Unknown);
                is_affected = true;
            }
        } else {
            let size = size_in_layout(node, container_type);
            let is_new = !matches!(old_size, ContainerSize::Known(_));
            if size != old_size && (is_new || !only_new) {
                data.set_size(size);
                is_affected = true;
            }
            if old_size == ContainerSize::Awaited {
                let element = unsafe { element.dangerous_style_element() };
                unsafe { element.set_dirty_descendants() };
                mark_way_to(element);
                has_affected = true;
            }
        }

        if is_affected {
            let uses_units = |style: &ComputedValues| {
                style
                    .flags
                    .contains(ComputedValueFlags::USES_CONTAINER_UNITS)
            };
            let styles = &element_data.styles;
            if data.depends_on_size() ||
                uses_units(style) ||
                styles
                    .pseudos
                    .as_array()
                    .iter()
                    .flatten()
                    .any(|style| uses_units(style))
            {
                element_data.hint.insert(RestyleHint::RESTYLE_SELF);
                mark_way_to(unsafe { element.dangerous_style_element() });
                has_affected = true;
            }
        }
        if !is_affected && !data.has_containers_inside() {
            continue;
        }
        nodes.extend(
            node.flat_tree_children()
                .filter(|child| child.is_element())
                .map(|child| (child, is_affected)),
        );
    }
    has_affected
}
