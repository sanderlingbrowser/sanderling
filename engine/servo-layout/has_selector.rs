/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: finds the elements whose style may change with `:has()` when others change.
//!
//! All other selectors look at elements before and above the one they match, so that a change is
//! followed downwards, while styles are computed. `:has()` looks the other way. Before styles are
//! computed, this follows each change upwards to the elements that a `:has()` has looked from, and
//! gives those a restyle hint. Stylo knows the way; here it is told of the changes:
//!
//! - of attributes and states, from the snapshots of the elements,
//! - of new elements, from the parents whose children have changed,
//! - of elements that are about to be removed, right away, as nobody knows later where they were.
//!
//! Nothing of it is done for elements that no `:has()` has looked at, which Stylo marks.

#![expect(unsafe_code)]

use std::cell::Cell;

use layout_api::{
    LayoutElement, LayoutNode, PendingRestyle, ReflowRequestRestyle, TrustedNodeAddress,
};
use rustc_hash::{FxHashMap, FxHashSet};
use script::layout_dom::{ServoDangerousStyleElement, ServoLayoutElement, ServoLayoutNode};
use selectors::Element as _;
use selectors::attr::CaseSensitivity;
use selectors::matching::ElementSelectorFlags;
use style::Atom;
use style::dom::{OpaqueNode, TElement, TNode};
use style::invalidation::element::element_wrapper::{ElementSnapshot, Snapshots};
use style::invalidation::element::invalidation_map::TSStateForInvalidation;
use style::invalidation::element::invalidator::{InvalidationResult, SiblingTraversalMap};
use style::invalidation::element::relative_selector::{
    DomMutationOperation, RelativeSelectorInvalidator,
};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::selector_parser::{Snapshot, SnapshotMap};
use style::stylist::Stylist;
use style::values::AtomIdent;
use stylo_dom::ElementState;

type Element<'dom> = ServoDangerousStyleElement<'dom>;

thread_local! {
    /// Whether an element got a hint, as Stylo's callback can only be a plain function.
    static AFFECTED: Cell<bool> = const { Cell::new(false) };
}

fn note_affected(element: Element<'_>, result: &InvalidationResult) {
    if !result.has_invalidated_self() &&
        !result.has_invalidated_descendants() &&
        !result.has_invalidated_siblings()
    {
        return;
    }
    AFFECTED.set(true);
    mark_way_to(element);
}

/// Makes sure that a traversal from the document element gets to `element`.
pub(crate) fn mark_way_to(element: Element<'_>) {
    let mut ancestor = element.traversal_parent();
    while let Some(element) = ancestor {
        unsafe { element.set_dirty_descendants() };
        ancestor = element.traversal_parent();
    }
}

/// Whether any stylesheet has a `:has()`.
fn is_used(stylist: &Stylist, element: Element<'_>) -> bool {
    let mut used = false;
    stylist.for_each_cascade_data_with_scope(element, |data, _| {
        used |= data.relative_invalidation_map_attributes().used;
    });
    used
}

/// The directions in which a `:has()` may have come to an element at this place.
fn search_path(parent: Option<Element<'_>>, previous: Option<Element<'_>>) -> ElementSelectorFlags {
    let from_parent = parent.map_or(ElementSelectorFlags::empty(), |parent| {
        parent.relative_selector_search_direction() &
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR
    });
    let from_previous = previous.map_or(ElementSelectorFlags::empty(), |previous| {
        previous.relative_selector_search_direction() &
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING
    });
    from_parent | from_previous
}

/// Whether a `:has()` may have looked at this element, so that its attributes matter even when
/// it has no style, as in a part of the page that is not shown.
pub(crate) fn may_be_searched(element: ServoLayoutElement<'_>) -> bool {
    let element = unsafe { element.dangerous_style_element() };
    !element.relative_selector_search_direction().is_empty() ||
        !search_path(element.parent_element(), element.prev_sibling_element()).is_empty()
}

fn invalidate_for_mutation(
    stylist: &Stylist,
    element: Element<'_>,
    siblings: SiblingTraversalMap<Element<'_>>,
    search_path: ElementSelectorFlags,
    operation: DomMutationOperation,
) {
    let with_subtree = matches!(
        operation,
        DomMutationOperation::Insert | DomMutationOperation::Remove
    );
    RelativeSelectorInvalidator {
        element,
        quirks_mode: stylist.quirks_mode(),
        snapshots: None,
        invalidated: note_affected,
        sibling_traversal_map: siblings,
    }
    .invalidate_relative_selectors_for_dom_mutation(
        with_subtree,
        stylist,
        search_path,
        operation,
    );
}

/// Handles the elements before and after a place where elements come or go, as in `:has(.a + .b)`.
fn invalidate_neighbours(
    stylist: &Stylist,
    previous: Option<Element<'_>>,
    next: Option<Element<'_>>,
    search_path: ElementSelectorFlags,
) {
    if let Some(element) = previous {
        invalidate_for_mutation(
            stylist,
            element,
            SiblingTraversalMap::new(element, element.prev_sibling_element(), next),
            search_path,
            DomMutationOperation::SideEffectPrevSibling,
        );
    }
    if let Some(element) = next {
        invalidate_for_mutation(
            stylist,
            element,
            SiblingTraversalMap::new(element, previous, element.next_sibling_element()),
            search_path,
            DomMutationOperation::SideEffectNextSibling,
        );
    }
}

/// The states that a script has given to an element or taken from it.
fn changed_custom_states(element: Element<'_>, snapshot: &Snapshot) -> Vec<AtomIdent> {
    let mut changed = Vec::new();
    if snapshot.has_custom_states() {
        snapshot.each_custom_state(|state| changed.push(state.clone()));
        element.each_custom_state(|state| {
            match changed.iter().position(|old| old == state) {
                Some(position) => drop(changed.swap_remove(position)),
                None => changed.push(state.clone()),
            }
        });
    }
    changed
}

/// Handles an element that counts in an `:nth-child(2 of .shown)` now, or not any more: its
/// siblings have other numbers then. `done` says for each parent whether all of its children are
/// handled, which happens with the second change, so that many changes do not take the square of
/// their number.
fn invalidate_numbers(
    stylist: &Stylist,
    element: Element<'_>,
    snapshots: &SnapshotMap,
    done: &mut FxHashMap<OpaqueNode, bool>,
) {
    let parent = element.parent_element();
    if parent.is_some_and(|parent| {
        !parent.has_selector_flags(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH_OF)
    }) {
        return;
    }
    let around = element.as_node().parent_node().map(|node| node.opaque());
    let was_handled = around.and_then(|around| done.get(&around).copied());
    if was_handled == Some(true) {
        return;
    }
    let Some(snapshot) = snapshots.get(&element) else {
        return;
    };
    let changed_states = snapshot
        .state()
        .map(|state| state ^ element.state())
        .unwrap_or(ElementState::empty());
    let changed_custom_states = changed_custom_states(element, snapshot);
    let counts = stylist.any_applicable_rule_data(element, |data| {
        let mut counts = data.has_nth_of_state_dependency(changed_states) ||
            changed_custom_states
                .iter()
                .any(|state| data.has_nth_of_custom_state_dependency(state));
        if snapshot.id_changed() {
            counts |= snapshot
                .id_attr()
                .into_iter()
                .chain(element.id())
                .any(|id| data.might_have_nth_of_id_dependency(id));
        }
        if snapshot.class_changed() {
            snapshot.each_class(|class| {
                counts |= data.might_have_nth_of_class_dependency(&class.0) &&
                    !element.has_class(class, CaseSensitivity::CaseSensitive)
            });
            element.each_class(|class| {
                counts |= data.might_have_nth_of_class_dependency(&class.0) &&
                    !snapshot.has_class(class, CaseSensitivity::CaseSensitive)
            });
        }
        snapshot.each_attr_changed(|name| {
            counts |= data.might_have_nth_of_attribute_dependency(name);
        });
        counts
    });
    if !counts {
        return;
    }

    let note = |sibling: Element<'_>| {
        if let Some(mut data) = sibling.mutate_data() {
            data.hint.insert(RestyleHint::restyle_subtree());
        }
    };
    let mut next = Some(element);
    while let Some(sibling) = next {
        note(sibling);
        next = sibling.next_sibling_element();
    }
    if let Some(around) = around {
        done.insert(around, was_handled.is_some());
    }
    // Only numbers that are counted from the end change for those before it.
    if was_handled.is_some() ||
        parent.is_none_or(|parent| parent.has_selector_flags(ElementSelectorFlags::HAS_SLOW_SELECTOR))
    {
        let mut previous = element.prev_sibling_element();
        while let Some(sibling) = previous {
            note(sibling);
            previous = sibling.prev_sibling_element();
        }
    }
    AFFECTED.set(true);
    mark_way_to(element);
}

/// Handles an element whose attributes or states have changed.
fn invalidate_for_snapshot(stylist: &Stylist, element: Element<'_>, snapshots: &SnapshotMap) {
    let Some(snapshot) = snapshots.get(&element) else {
        return;
    };
    let mut ids: Vec<Atom> = Vec::new();
    if snapshot.id_changed() {
        ids.extend(snapshot.id_attr().cloned());
        ids.extend(element.id().cloned());
    }
    let mut classes = Vec::new();
    if snapshot.class_changed() {
        snapshot.each_class(|class| classes.push(class.clone()));
        element.each_class(|class| {
            // Those that were there before and still are have not changed.
            match classes.iter().position(|old| old == class) {
                Some(position) => drop(classes.swap_remove(position)),
                None => classes.push(class.clone()),
            }
        });
    }
    let old_classes: Vec<Atom> = classes.iter().map(|class| class.0.clone()).collect();
    let changed_custom_states = changed_custom_states(element, snapshot);
    let changed_states = snapshot
        .state()
        .map(|state| state ^ element.state())
        .unwrap_or(ElementState::empty());

    let snapshots = Snapshots::new(snapshots);
    RelativeSelectorInvalidator {
        element,
        quirks_mode: stylist.quirks_mode(),
        snapshots: Some(&snapshots),
        invalidated: note_affected,
        sibling_traversal_map: SiblingTraversalMap::default(),
    }
    .invalidate_relative_selectors_for_this(
        stylist,
        |element, scope, data, quirks_mode, collector| {
            let map = data.relative_selector_invalidation_map();
            for id in &ids {
                for dependency in map
                    .id_to_selector
                    .get(id, quirks_mode)
                    .into_iter()
                    .flatten()
                {
                    collector.add_dependency(dependency, *element, scope);
                }
            }
            for class in &classes {
                for dependency in map
                    .class_to_selector
                    .get(class, quirks_mode)
                    .into_iter()
                    .flatten()
                {
                    collector.add_dependency(dependency, *element, scope);
                }
            }
            snapshot.each_attr_changed(|name| {
                for dependency in map
                    .other_attribute_affecting_selectors
                    .get(name)
                    .into_iter()
                    .flatten()
                {
                    collector.add_dependency(dependency, *element, scope);
                }
            });
            for state in &changed_custom_states {
                for dependency in map
                    .custom_state_affecting_selectors
                    .get(state)
                    .into_iter()
                    .flatten()
                {
                    collector.add_dependency(dependency, *element, scope);
                }
            }
            if !changed_states.is_empty() {
                map.state_affecting_selectors.lookup_with_additional(
                    *element,
                    quirks_mode,
                    ids.first(),
                    &old_classes,
                    changed_states,
                    |dependency| {
                        if dependency.state.intersects(changed_states) {
                            collector.add_dependency(&dependency.dep, *element, scope);
                        }
                        true
                    },
                );
            }
        },
    );
}

/// Handles `:empty` or `:nth-child()` and the like inside of a `:has()`, for one element.
fn invalidate_for_place(stylist: &Stylist, element: Element<'_>, for_empty: bool) {
    RelativeSelectorInvalidator {
        element,
        quirks_mode: stylist.quirks_mode(),
        snapshots: None,
        invalidated: note_affected,
        sibling_traversal_map: SiblingTraversalMap::default(),
    }
    .invalidate_relative_selectors_for_this(
        stylist,
        |element, scope, data, quirks_mode, collector| {
            let map = &data
                .relative_invalidation_map_attributes()
                .ts_state_to_selector;
            if map.is_empty() {
                return;
            }
            map.lookup_with_additional(
                *element,
                quirks_mode,
                None,
                &[],
                ElementState::empty(),
                |dependency| {
                    if dependency.state.contains(TSStateForInvalidation::EMPTY) == for_empty {
                        collector.add_dependency(&dependency.dep, *element, scope);
                    }
                    true
                },
            );
        },
    );
}

/// Handles a parent whose children are not the same as when styles were last computed. New are
/// those that have no style yet, and those in `moved`.
fn invalidate_for_children(
    stylist: &Stylist,
    parent: ServoLayoutNode<'_>,
    moved: &FxHashSet<OpaqueNode>,
) {
    let children: Vec<_> = parent
        .dom_children()
        .filter_map(|child| {
            let element = child.as_element()?;
            let is_new = element.style_data().is_none() || moved.contains(&child.opaque());
            Some((unsafe { element.dangerous_style_element() }, is_new))
        })
        .collect();
    let parent = parent
        .as_element()
        .map(|parent| unsafe { parent.dangerous_style_element() });

    let mut index = 0;
    while index < children.len() {
        if !children[index].1 {
            index += 1;
            continue;
        }
        let start = index;
        let end = children[start..]
            .iter()
            .position(|(_, is_new)| !is_new)
            .map_or(children.len(), |length| start + length);
        index = end;

        let previous = start.checked_sub(1).map(|index| children[index].0);
        let next = children.get(end).map(|(element, _)| *element);
        let search_path = search_path(parent, previous);
        if search_path.is_empty() {
            continue;
        }
        let mut before = previous;
        for (element, _) in &children[start..end] {
            // The others that are new must not be taken for ones that have matched before, except
            // for those that have been handled already.
            invalidate_for_mutation(
                stylist,
                *element,
                SiblingTraversalMap::new(*element, before, next),
                search_path,
                DomMutationOperation::Insert,
            );
            before = Some(*element);
        }
        invalidate_neighbours(stylist, previous, next, search_path);
    }

    let Some(parent) = parent else {
        return;
    };
    if parent.has_selector_flags(ElementSelectorFlags::HAS_EMPTY_SELECTOR) {
        invalidate_for_place(stylist, parent, true);
    }
    if [
        ElementSelectorFlags::HAS_SLOW_SELECTOR,
        ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS,
        ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR,
    ]
    .into_iter()
    .any(|flag| parent.has_selector_flags(flag))
    {
        for (element, _) in children.iter().filter(|(_, is_new)| !is_new) {
            invalidate_for_place(stylist, *element, false);
        }
    }
}

/// Handles all changes since styles were last computed, except for elements that are gone.
/// Returns whether an element may have a new style. The traversal then has to start from the
/// document element.
pub(crate) fn invalidate_before_restyle(
    stylist: &Stylist,
    root: Element<'_>,
    elements_with_snapshot: &[ServoLayoutElement<'_>],
    snapshots: &SnapshotMap,
    restyle: &ReflowRequestRestyle,
) -> bool {
    AFFECTED.set(false);
    // Shadow trees have their own stylesheets, so this has to be asked for each element there.
    let is_used_in_document = is_used(stylist, root);
    let is_used = |element: Element<'_>| {
        is_used_in_document || (element.containing_shadow().is_some() && is_used(stylist, element))
    };

    let mut done = FxHashMap::default();
    for element in elements_with_snapshot {
        let element = unsafe { element.dangerous_style_element() };
        invalidate_numbers(stylist, element, snapshots, &mut done);
        if is_used(element) {
            invalidate_for_snapshot(stylist, element, snapshots);
        }
    }
    let moved = restyle
        .moved_nodes
        .iter()
        .map(|node| unsafe { ServoLayoutNode::new(node) }.opaque())
        .collect();
    for parent in &restyle.changed_parents {
        let parent = unsafe { ServoLayoutNode::new(parent) };
        let first = parent.dom_children().find_map(|child| child.as_element());
        let Some(element) = first.or_else(|| parent.as_element()) else {
            continue;
        };
        if is_used(unsafe { element.dangerous_style_element() }) {
            invalidate_for_children(stylist, parent, &moved);
        }
    }
    AFFECTED.replace(false)
}

/// Handles an element that is about to be removed or moved away, with the changes in it since
/// styles were last computed. Returns the same as [`invalidate_before_restyle`].
pub(crate) fn invalidate_before_removal(
    stylist: &Stylist,
    node: TrustedNodeAddress,
    changes: Vec<(TrustedNodeAddress, PendingRestyle)>,
) -> bool {
    let node = unsafe { ServoLayoutNode::new(&node) };
    let Some(element) = node.as_element() else {
        return false;
    };
    let element = unsafe { element.dangerous_style_element() };
    if !is_used(stylist, element) {
        return false;
    }
    let previous = element.prev_sibling_element();
    let next = element.next_sibling_element();
    let search_path = search_path(element.parent_element(), previous);
    if search_path.is_empty() {
        return false;
    }

    AFFECTED.set(false);
    // Whatever matched before the changes is to be found by its old attributes.
    let mut snapshots = SnapshotMap::new();
    let mut changed = Vec::new();
    for (address, restyle) in changes {
        let node = unsafe { ServoLayoutNode::new(&address) };
        if let (Some(element), Some(snapshot)) = (node.as_element(), restyle.snapshot) {
            element.set_has_snapshot();
            snapshots.insert(element.as_node().opaque(), snapshot);
            changed.push(element);
        }
    }
    for element in &changed {
        invalidate_for_snapshot(
            stylist,
            unsafe { element.dangerous_style_element() },
            &snapshots,
        );
    }
    for element in &changed {
        element.unset_snapshot_flags();
    }

    invalidate_for_mutation(
        stylist,
        element,
        SiblingTraversalMap::new(element, previous, next),
        search_path,
        DomMutationOperation::Remove,
    );
    invalidate_neighbours(stylist, previous, next, search_path);
    AFFECTED.replace(false)
}
