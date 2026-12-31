/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: finds the shadow trees whose styles may change with `:host-context()`.
//!
//! Stylo looks for what depends on a changed element in the stylesheets of the element's own tree.
//! `:host-context()` is in the stylesheets of another tree, further down. So before styles are
//! computed, this goes from the hosts of trees that have one up to the changed elements.

#![expect(unsafe_code)]

use layout_api::LayoutElement;
use rustc_hash::FxHashMap;
use script::layout_dom::{
    ServoDangerousStyleDocument, ServoDangerousStyleElement, ServoLayoutElement,
};
use selectors::Element as _;
use style::dom::{TElement, TNode, TShadowRoot};
use style::invalidation::element::element_wrapper::ElementSnapshot;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::selector_parser::SnapshotMap;
use style::servo::selector_parser::ServoElementSnapshot;
use style::stylist::HostContextDependencies;
use stylo_dom::ElementState;

use crate::has_selector::mark_way_to;

/// Whether an argument of `:host-context()` may match `element` now and did not before, or the
/// other way around.
fn is_affected(
    dependencies: &HostContextDependencies,
    element: ServoDangerousStyleElement<'_>,
    snapshot: &ServoElementSnapshot,
) -> bool {
    if snapshot.id_changed() &&
        [snapshot.id_attr(), element.id()]
            .into_iter()
            .flatten()
            .any(|id| {
                dependencies
                    .ids
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(id))
            })
    {
        return true;
    }

    if snapshot.class_changed() && !dependencies.classes.is_empty() {
        let mut old = Vec::new();
        snapshot.each_class(|class| old.push(class.clone()));
        let mut new = Vec::new();
        element.each_class(|class| new.push(class.clone()));
        let has_changed = |class: &&style::values::AtomIdent| {
            old.contains(class) != new.contains(class) &&
                dependencies
                    .classes
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(&class.0))
        };
        if old.iter().chain(new.iter()).any(|class| has_changed(&class)) {
            return true;
        }
    }

    let mut has_attribute = false;
    if !dependencies.attributes.is_empty() {
        snapshot.each_attr_changed(|name| has_attribute |= dependencies.attributes.contains(name));
    }
    let changed_states = snapshot
        .state()
        .map_or(ElementState::empty(), |state| state ^ element.state());
    has_attribute || dependencies.states.intersects(changed_states)
}

/// Gives the hosts of those trees a hint. Returns whether there are any. The traversal then has to
/// start from the document element.
pub(crate) fn invalidate_before_restyle(
    document: ServoDangerousStyleDocument<'_>,
    elements_with_snapshot: &[ServoLayoutElement<'_>],
    snapshots: &SnapshotMap,
) -> bool {
    if elements_with_snapshot.is_empty() {
        return false;
    }

    // Sanderling: early-return immediately when the document has no shadow roots.
    let mut shadow_roots = document.shadow_roots().peekable();
    if shadow_roots.peek().is_none() {
        return false;
    }

    let mut changed = None;
    let mut any_affected = false;
    for shadow_root in shadow_roots {
        let Some(dependencies) = shadow_root
            .style_data()
            .map(|data| data.host_context_dependencies())
            .filter(|dependencies| dependencies.used)
        else {
            continue;
        };
        let changed = changed.get_or_insert_with(|| {
            elements_with_snapshot
                .iter()
                .filter_map(|element| {
                    let element = unsafe { element.dangerous_style_element() };
                    Some((element.as_node().opaque(), snapshots.get(&element)?))
                })
                .collect::<FxHashMap<_, _>>()
        });

        let host = shadow_root.host();
        let mut current = Some(host);
        while let Some(element) = current {
            if changed
                .get(&element.as_node().opaque())
                .is_some_and(|snapshot| is_affected(dependencies, element, snapshot))
            {
                if let Some(mut data) = host.mutate_data() {
                    data.hint.insert(RestyleHint::restyle_subtree());
                    drop(data);
                    mark_way_to(host);
                    any_affected = true;
                }
                break;
            }
            current = element
                .parent_element()
                .or_else(|| element.containing_shadow_host());
        }
    }
    any_affected
}
