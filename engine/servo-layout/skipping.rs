/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `content-visibility`, <https://drafts.csswg.org/css-contain-2/#content-visibility>.
//!
//! What is in an element with `content-visibility: auto` gets no styles and no boxes until the
//! element comes near to what can be seen. Until then it has the size that `contain-intrinsic-size`
//! says. After a layout for the display, [`show_near`] looks for elements that are near, and there
//! is another layout with what is in them. They keep their contents from then on.
//!
//! Who asks for the place of something in such an element gets an answer, as in other browsers: the
//! script thread has its contents measured before (`layout_reflow_around` in `window.rs`). They then
//! have boxes that are not painted and do not count for the size of the element. This is so with
//! `content-visibility: hidden` as well.

#![expect(unsafe_code)]

use std::sync::Weak;

use app_units::Au;
use euclid::default::{Rect, Size2D};
use embedder_traits::UntrustedNodeAddress;
use layout_api::{DangerousStyleElement, LayoutElement, LayoutNode, Skipping};
use script::layout_dom::ServoLayoutNode;
use style::dom::{NodeInfo, OpaqueNode, TElement, TNode};
use style::properties::ComputedValues;
use style::selector_parser::RestyleDamage;
use style::traversal::clear_descendant_data;
use style::values::computed::{Contain, ContentVisibility};

use crate::fragment_tree::BoxFragment;
use crate::geom::PhysicalSize;
use crate::has_selector::mark_way_to;

/// What is no farther away than this many times the height of the window counts as near. The painter
/// scrolls without waiting for a layout.
const NEAR: f32 = 1.5;

/// After scrolling this many times the height of the window, something else may be near.
pub(crate) const FAR: f32 = 0.5;

/// Whether the contents of an element that got its style just now are left out.
pub(crate) fn has_to_skip_contents<'dom, E>(element: E, style: &ComputedValues, is_allowed: bool) -> bool
where
    E: DangerousStyleElement<'dom> + TElement,
{
    let layout_element = element.layout_element();
    let Some(state) = layout_element.style_data().map(|data| &data.skipping) else {
        return false;
    };
    let wanted = style.used_content_visibility();
    if wanted == ContentVisibility::Visible && state.get() == Skipping::No {
        return false;
    }
    // The styles of what is in a drawing go into its picture.
    let can_skip = !element.is_svg_element() && element.traversal_parent().is_some();
    let old = state.get();
    let new = match wanted {
        ContentVisibility::Hidden if can_skip => match old {
            Skipping::UntilNear | Skipping::Always => Skipping::Always,
            Skipping::MeasuredUntilNear | Skipping::MeasuredAlways => Skipping::MeasuredAlways,
            Skipping::No | Skipping::NoMore => {
                unsafe { clear_descendant_data(element) };
                Skipping::Always
            },
        },
        ContentVisibility::Auto if can_skip && is_allowed => match old {
            Skipping::UntilNear | Skipping::Always => Skipping::UntilNear,
            Skipping::MeasuredUntilNear | Skipping::MeasuredAlways => Skipping::MeasuredUntilNear,
            Skipping::NoMore => Skipping::NoMore,
            Skipping::No => {
                let mut children = element
                    .traversal_children()
                    .filter_map(|child| child.as_element());
                match children.any(|child| child.has_data()) {
                    true => Skipping::NoMore,
                    false => Skipping::UntilNear,
                }
            },
        },
        _ => Skipping::No,
    };
    if wanted != ContentVisibility::Auto {
        state.forget_what_was_told();
    }
    if new != old {
        state.set(new);
    }
    state.leaves_out()
}

/// Whether what is in an element is not rendered now. It may have boxes all the same.
pub(crate) fn skips_contents(node: ServoLayoutNode<'_>) -> bool {
    node.as_element()
        .and_then(|element| element.style_data())
        .is_some_and(|data| data.skipping.skips())
}

/// Whether what is in an element has no boxes at all.
pub(crate) fn leaves_out_contents(node: ServoLayoutNode<'_>) -> bool {
    node.as_element()
        .and_then(|element| element.style_data())
        .is_some_and(|data| data.skipping.leaves_out())
}

/// Changes the state of an element with the next layout, if `change` has another one for it.
fn change(node: ServoLayoutNode<'_>, change: impl Fn(Skipping) -> Option<Skipping>) -> bool {
    let Some(element) = node.as_element() else {
        return false;
    };
    let Some(data) = element.style_data() else {
        return false;
    };
    let Some(new) = change(data.skipping.get()) else {
        return false;
    };
    data.skipping.set(new);
    data.element_data
        .borrow_mut()
        .damage
        .insert(RestyleDamage::reconstruct());
    let element = unsafe { element.dangerous_style_element() };
    unsafe { element.set_dirty_descendants() };
    mark_way_to(element);
    true
}

/// An element that waits to be near gets its contents.
fn show(node: ServoLayoutNode<'_>) -> bool {
    change(node, |state| {
        matches!(state, Skipping::UntilNear | Skipping::MeasuredUntilNear)
            .then_some(Skipping::NoMore)
    })
}

/// What is in an element gets boxes, without being rendered.
fn measure(node: ServoLayoutNode<'_>, also_hidden: bool) -> bool {
    change(node, |state| match state {
        Skipping::UntilNear => Some(Skipping::MeasuredUntilNear),
        Skipping::Always if also_hidden => Some(Skipping::MeasuredAlways),
        _ => None,
    })
}

/// Measures what `node` is in, and with `inside` also what is in it.
pub(crate) fn measure_around(node: ServoLayoutNode<'_>, inside: bool) -> bool {
    let mut has_changed = false;
    let mut ancestor = unsafe { node.dangerous_flat_tree_parent() };
    while let Some(node) = ancestor {
        has_changed |= measure(node, true);
        ancestor = unsafe { node.dangerous_flat_tree_parent() };
    }
    if inside {
        let mut nodes = vec![node];
        while let Some(node) = nodes.pop() {
            has_changed |= measure(node, false);
            nodes.extend(node.flat_tree_children().filter(|child| child.is_element()));
        }
    }
    has_changed
}

/// The elements of boxes.
///
/// # Safety
///
/// Boxes do not keep their elements alive. So this, and all that takes such a list, may only be used
/// within a reflow, after the stacking context tree with this list has been built: every box in it
/// was made for the document as it is, and no script runs before the reflow is over. At any other
/// time a script may have removed an element, and the garbage collector may have freed it.
unsafe fn nodes<'dom>(boxes: &[Weak<BoxFragment>]) -> impl Iterator<Item = ServoLayoutNode<'dom>> {
    boxes
        .iter()
        .filter_map(Weak::upgrade)
        .filter_map(|fragment| fragment.base.tag)
        .map(|tag| unsafe { ServoLayoutNode::from_opaque(tag.node) })
}

/// The elements in `skipped` that are near get their contents with the next layout. Returns whether
/// there are any. `place_of` gives the border box as seen in the window.
///
/// # Safety
///
/// See [`nodes`].
pub(crate) unsafe fn show_near(
    skipped: &[Weak<BoxFragment>],
    viewport: Size2D<Au>,
    place_of: impl Fn(ServoLayoutNode<'_>) -> Option<Rect<Au>>,
) -> bool {
    let reach = viewport.height.scale_by(NEAR);
    let mut has_shown = false;
    for node in unsafe { nodes(skipped) } {
        // An empty one has to be found as well, so this does not ask for an intersection.
        let is_near = place_of(node).is_none_or(|place| {
            place.min_x() <= viewport.width + reach &&
                place.max_x() >= -reach &&
                place.min_y() <= viewport.height + reach &&
                place.max_y() >= -reach
        });
        has_shown |= is_near && show(node);
    }
    has_shown
}

/// Notes the sizes of boxes with `contain-intrinsic-size: auto`, for when their contents are skipped.
///
/// # Safety
///
/// See [`nodes`].
pub(crate) unsafe fn remember_sizes(boxes: &[Weak<BoxFragment>]) {
    for fragment in boxes.iter().filter_map(Weak::upgrade) {
        let Some(tag) = fragment.base.tag else {
            continue;
        };
        let node = unsafe { ServoLayoutNode::from_opaque(tag.node) };
        if let Some(data) = node.as_element().and_then(|element| element.style_data()) {
            let size = fragment.content_rect().size;
            if !fragment.style().used_containment().contains(Contain::SIZE) {
                data.skipping.remember(size.width, size.height);
            }
        }
    }
}

/// The elements with `content-visibility: auto` among these for which an event is due.
///
/// # Safety
///
/// See [`nodes`]. The addresses that are added to `changes` are good for as long.
pub(crate) unsafe fn changes(
    boxes: &[Weak<BoxFragment>],
    is_skipped: bool,
    changes: &mut Vec<(UntrustedNodeAddress, bool)>,
) {
    for fragment in boxes.iter().filter_map(Weak::upgrade) {
        let Some(tag) = fragment.base.tag else {
            continue;
        };
        if fragment.style().used_content_visibility() != ContentVisibility::Auto {
            continue;
        }
        let node = unsafe { ServoLayoutNode::from_opaque(tag.node) };
        if let Some(data) = node.as_element().and_then(|element| element.style_data()) &&
            data.skipping.tell(is_skipped)
        {
            changes.push((tag.node.into(), is_skipped));
        }
    }
}

/// What [`remember_sizes`] has noted for an element.
pub(crate) fn remembered_size(node: OpaqueNode) -> Option<PhysicalSize<Au>> {
    // Who asks is a box that was made for the document as it is now.
    let node = unsafe { ServoLayoutNode::from_opaque(node) };
    let data = node.as_element()?.style_data()?;
    let (width, height) = data.skipping.remembered()?;
    Some(PhysicalSize::new(width, height))
}
