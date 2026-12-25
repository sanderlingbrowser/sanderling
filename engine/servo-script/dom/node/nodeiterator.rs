/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::callback::{OwnerWindow, RootedCallback, TracedCallback};
use script_bindings::reflector::{Reflector, reflect_weak_referenceable_dom_object};

use crate::dom::bindings::callback::ExceptionHandling::Rethrow;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::NodeFilterBinding::{NodeFilter, NodeFilterConstants};
use crate::dom::bindings::codegen::Bindings::NodeIteratorBinding::NodeIteratorMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::root::{Dom, DomRoot, MutDom, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;

#[dom_struct]
pub(crate) struct NodeIterator {
    reflector_: Reflector,
    root_node: Dom<Node>,
    #[ignore_malloc_size_of = "Defined in rust-mozjs"]
    reference_node: MutDom<Node>,
    pointer_before_reference_node: Cell<bool>,
    what_to_show: u32,
    filter: Filter,
    active: Cell<bool>,
    /// Where [`Self::traverse`] is at, while it runs.
    candidate_node: MutNullableDom<Node>,
    pointer_before_candidate_node: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Next,
    Previous,
}

impl NodeIterator {
    fn new_inherited(
        root_node: &Node,
        what_to_show: u32,
        node_filter: Option<RootedCallback<NodeFilter>>,
    ) -> NodeIterator {
        NodeIterator {
            reflector_: Reflector::new(),
            root_node: Dom::from_ref(root_node),
            reference_node: MutDom::new(root_node),
            pointer_before_reference_node: Cell::new(true),
            what_to_show,
            filter: match node_filter {
                None => Filter::None,
                Some(callback) => Filter::Callback(callback.to_traced()),
            },
            active: Cell::new(false),
            candidate_node: Default::default(),
            pointer_before_candidate_node: Cell::new(false),
        }
    }

    pub(crate) fn new_with_filter(
        cx: &mut JSContext,
        document: &Document,
        root_node: &Node,
        what_to_show: u32,
        node_filter: Option<RootedCallback<NodeFilter>>,
    ) -> DomRoot<NodeIterator> {
        let iterator = reflect_weak_referenceable_dom_object(
            cx,
            Rc::new(NodeIterator::new_inherited(
                root_node,
                what_to_show,
                node_filter,
            )),
            document.window(),
        );
        root_node.owner_doc().node_iterators().track(&iterator);
        iterator
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        document: &Document,
        root_node: &Node,
        what_to_show: u32,
        node_filter: Option<RootedCallback<NodeFilter>>,
    ) -> DomRoot<NodeIterator> {
        NodeIterator::new_with_filter(cx, document, root_node, what_to_show, node_filter)
    }
}

impl NodeIteratorMethods<crate::DomTypeHolder> for NodeIterator {
    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-root>
    fn Root(&self) -> DomRoot<Node> {
        DomRoot::from_ref(&*self.root_node)
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-whattoshow>
    fn WhatToShow(&self) -> u32 {
        self.what_to_show
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-filter>
    fn GetFilter(&self, cx: &JSContext) -> Option<RootedCallback<NodeFilter>> {
        match self.filter {
            Filter::None => None,
            Filter::Callback(ref nf) => Some(nf.root(cx)),
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-referencenode>
    fn ReferenceNode(&self) -> DomRoot<Node> {
        self.reference_node.get()
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-pointerbeforereferencenode>
    fn PointerBeforeReferenceNode(&self) -> bool {
        self.pointer_before_reference_node.get()
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-nextnode>
    fn NextNode(&self, cx: &mut JSContext) -> Fallible<Option<DomRoot<Node>>> {
        self.traverse(cx, Direction::Next)
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-previousnode>
    fn PreviousNode(&self, cx: &mut JSContext) -> Fallible<Option<DomRoot<Node>>> {
        self.traverse(cx, Direction::Previous)
    }

    /// <https://dom.spec.whatwg.org/#dom-nodeiterator-detach>
    fn Detach(&self) {
        // This method intentionally left blank.
    }
}

impl NodeIterator {
    /// <https://dom.spec.whatwg.org/#concept-nodeiterator-traverse>
    ///
    /// Sanderling: the filter can remove nodes. Where the traversal is at is therefore kept in
    /// `candidate_node`, which [`Self::pre_remove_steps`] moves out of the removed nodes.
    fn traverse(
        &self,
        cx: &mut JSContext,
        direction: Direction,
    ) -> Fallible<Option<DomRoot<Node>>> {
        // The filter ran this. Leave the traversal that called the filter alone.
        if self.active.get() {
            return Err(Error::InvalidState(Some(
                "Node iterator cannot be active".into(),
            )));
        }
        self.candidate_node.set(Some(&self.reference_node.get()));
        self.pointer_before_candidate_node
            .set(self.pointer_before_reference_node.get());
        let result = self.traverse_from_candidate(cx, direction);
        self.candidate_node.set(None);
        result
    }

    fn traverse_from_candidate(
        &self,
        cx: &mut JSContext,
        direction: Direction,
    ) -> Fallible<Option<DomRoot<Node>>> {
        let before = direction == Direction::Previous;
        while let Some(candidate) = self.candidate_node.get() {
            // Step 3.1. Move past the node if the pointer is on the other side of it, and
            // otherwise to the node after or before it.
            let node = if self.pointer_before_candidate_node.get() != before {
                self.pointer_before_candidate_node.set(before);
                candidate
            } else {
                let next = match direction {
                    Direction::Next => candidate
                        .following_nodes(&self.root_node, ShadowIncluding::No)
                        .next(),
                    Direction::Previous => candidate.preceding_nodes(&self.root_node).next(),
                };
                let Some(next) = next else {
                    return Ok(None);
                };
                self.candidate_node.set(Some(&next));
                next
            };

            // Step 3.2. Let result be the result of filtering node within iterator.
            // Step 3.3. If result is FILTER_ACCEPT, then break.
            if self.accept_node(cx, &node)? == NodeFilterConstants::FILTER_ACCEPT {
                // Step 4. Set iterator's reference to node.
                // Step 5. Set iterator's pointer before reference to beforeNode.
                if let Some(candidate) = self.candidate_node.get() {
                    self.reference_node.set(&candidate);
                    self.pointer_before_reference_node
                        .set(self.pointer_before_candidate_node.get());
                }
                // Step 6. Return node.
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    /// <https://dom.spec.whatwg.org/#nodeiterator-pre-removing-steps>
    pub(crate) fn pre_remove_steps(&self, removed: &Node) {
        // Step 1. If toBeRemovedNode is an inclusive ancestor of nodeIterator's root, then return.
        if let Some((node, before)) = self.position_after_removal(
            &self.reference_node.get(),
            self.pointer_before_reference_node.get(),
            removed,
        ) {
            self.reference_node.set(&node);
            self.pointer_before_reference_node.set(before);
        }
        if let Some(candidate) = self.candidate_node.get() &&
            let Some((node, before)) = self.position_after_removal(
                &candidate,
                self.pointer_before_candidate_node.get(),
                removed,
            )
        {
            self.candidate_node.set(Some(&node));
            self.pointer_before_candidate_node.set(before);
        }
    }

    /// Where a pointer next to `reference` has to go when `removed` is removed, or `None` if
    /// it can stay.
    fn position_after_removal(
        &self,
        reference: &Node,
        pointer_before: bool,
        removed: &Node,
    ) -> Option<(DomRoot<Node>, bool)> {
        // Step 1.
        if !removed.is_inclusive_ancestor_of(reference) ||
            removed.is_inclusive_ancestor_of(&self.root_node)
        {
            return None;
        }

        // Step 2. If the pointer is before the reference:
        if pointer_before {
            // Step 2.1. Let next be the first node following toBeRemovedNode that is in the
            // root's tree and not in toBeRemovedNode.
            let next = removed
                .inclusive_ancestors(ShadowIncluding::No)
                .take_while(|ancestor| **ancestor != *self.root_node)
                .find_map(|ancestor| ancestor.GetNextSibling());
            // Step 2.2. If next is non-null, then set the reference to next and return.
            if let Some(next) = next {
                return Some((next, true));
            }
            // Step 2.3. Otherwise, set the pointer before reference to false.
        }

        // Step 3. Set the reference to toBeRemovedNode's parent, if its previous sibling is
        // null, and to the last inclusive descendant of its previous sibling otherwise.
        let node = match removed.GetPreviousSibling() {
            None => removed.GetParentNode()?,
            Some(previous) => previous
                .descending_last_children()
                .last()
                .unwrap_or(previous),
        };
        Some((node, false))
    }

    /// <https://dom.spec.whatwg.org/#concept-node-filter>
    fn accept_node(&self, cx: &mut JSContext, node: &Node) -> Fallible<u16> {
        // Step 1.
        if self.active.get() {
            return Err(Error::InvalidState(Some(
                "Node iterator cannot be active".into(),
            )));
        }
        // Step 2.
        let n = node.NodeType() - 1;
        // Step 3.
        if (self.what_to_show & (1 << n)) == 0 {
            return Ok(NodeFilterConstants::FILTER_SKIP);
        }

        match self.filter {
            // Step 4.
            Filter::None => Ok(NodeFilterConstants::FILTER_ACCEPT),
            Filter::Callback(ref callback) => {
                // Step 5.
                self.active.set(true);
                // Step 6.
                let result = callback.AcceptNode_(cx, self, node, Rethrow);
                // Step 7.
                self.active.set(false);
                // Step 8.
                result
            },
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum Filter {
    None,
    Callback(TracedCallback<NodeFilter>),
}

impl OwnerWindow<crate::DomTypeHolder> for NodeIterator {}
