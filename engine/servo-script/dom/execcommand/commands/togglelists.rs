/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: The commands `insertOrderedList` and `insertUnorderedList`, which Servo lacks.

use std::collections::VecDeque;

use js::context::JSContext;
use script_bindings::inheritance::Castable;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::commands::outdent::outdent;
use crate::dom::execcommand::contenteditable::node::{
    NodeOrString, is_allowed_child, record_the_values, restore_the_values, split_the_parent,
    wrap_node_list,
};
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmllielement::HTMLLIElement;
use crate::dom::html::htmlolistelement::HTMLOListElement;
use crate::dom::html::htmlulistelement::HTMLUListElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;
use crate::dom::range::Range;
use crate::dom::selection::Selection;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ListKind {
    Ordered,
    Unordered,
}

impl ListKind {
    fn tag(self) -> &'static str {
        match self {
            ListKind::Ordered => "ol",
            ListKind::Unordered => "ul",
        }
    }

    fn other(self) -> Self {
        match self {
            ListKind::Ordered => ListKind::Unordered,
            ListKind::Unordered => ListKind::Ordered,
        }
    }

    fn is(self, node: &Node) -> bool {
        match self {
            ListKind::Ordered => node.is::<HTMLOListElement>(),
            ListKind::Unordered => node.is::<HTMLUListElement>(),
        }
    }

    /// Whether the node is such a list, its child, or a child of an item of it.
    fn holds(self, node: &Node) -> bool {
        self.is(node) ||
            node.GetParentNode().is_some_and(|parent| {
                self.is(&parent) ||
                    (parent.is::<HTMLLIElement>() &&
                        parent
                            .GetParentNode()
                            .is_some_and(|grandparent| self.is(&grandparent)))
            })
    }

    fn is_within(self, node: &Node) -> bool {
        node.traverse_preorder(ShadowIncluding::No)
            .any(|descendant| self.is(&descendant))
    }
}

fn is_list(node: &Node) -> bool {
    node.is::<HTMLOListElement>() || node.is::<HTMLUListElement>()
}

/// <https://w3c.github.io/editing/docs/execCommand/#selection's-list-state>
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct ListState {
    /// There is a list of this kind, but also something else.
    has_ordered: bool,
    has_unordered: bool,
    all: Option<ListKind>,
}

impl ListState {
    pub(crate) fn is(&self, kind: ListKind) -> bool {
        self.all == Some(kind)
    }

    pub(crate) fn is_mixed(&self, kind: ListKind) -> bool {
        self.all.is_none() &&
            match kind {
                ListKind::Ordered => self.has_ordered,
                ListKind::Unordered => self.has_unordered,
            }
    }
}

fn nodes_for_lists(cx: &mut JSContext, range: &Range) -> Vec<DomRoot<Node>> {
    // For each node contained in the range, append node if the last member of node list (if any) is
    // not an ancestor of node; node is editable; node is not an indentation element; and node is
    // either an ol or ul, or the child of an ol or ul, or an allowed child of "li".
    range.outermost_contained_nodes(cx, |cx, node| {
        node.is_editable(cx) &&
            !node
                .downcast::<Element>()
                .is_some_and(|element| element.is_indentation_element()) &&
            (is_list(node) ||
                node.GetParentNode().is_some_and(|parent| is_list(&parent)) ||
                is_allowed_child(
                    NodeOrString::from_node(node, cx.no_gc()),
                    NodeOrString::String("li".to_owned()),
                ))
    })
}

pub(crate) fn list_state(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
) -> ListState {
    // Step 1. If the active range is null, return "none".
    let Some(range) = selection.active_range(cx) else {
        return ListState::default();
    };
    // Step 2. Block-extend the active range, and let new range be the result.
    // Step 3 and 4. Find the nodes.
    let new_range = range.block_extend(cx, document);
    let node_list = nodes_for_lists(cx, &new_range);
    // Step 5. If node list is empty, return "none".
    if node_list.is_empty() {
        return ListState::default();
    }
    // Step 6 and 7. All are in lists of one kind, and there is none of the other.
    for kind in [ListKind::Ordered, ListKind::Unordered] {
        if node_list
            .iter()
            .all(|node| kind.holds(node) && !kind.other().is_within(node))
        {
            return ListState {
                all: Some(kind),
                ..Default::default()
            };
        }
    }
    // Step 8 to 11. Some are in lists, or contain them.
    let has = |kind: ListKind| {
        node_list
            .iter()
            .any(|node| kind.holds(node) || kind.is_within(node))
    };
    ListState {
        has_ordered: has(ListKind::Ordered),
        has_unordered: has(ListKind::Unordered),
        all: None,
    }
}

/// <https://w3c.github.io/editing/docs/execCommand/#toggle-lists>
pub(crate) fn execute_toggle_lists_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    kind: ListKind,
) -> bool {
    // Step 1. Let mode be "disable" if the selection's list state is tag name, and "enable" otherwise.
    let is_enabling = !list_state(cx, document, selection).is(kind);
    // Step 2. Let other tag name be "ol" if tag name is "ul", and "ul" if tag name is "ol".
    let other = kind.other();

    // Step 3. Let items be a list of all lis that are inclusive ancestors of the active range's start
    // and/or end node.
    // Step 4. For each item in items, normalize sublists of item.
    for item in selection.expect_active_range(cx).list_items_around() {
        item.normalize_sublists(cx);
    }

    // Step 5. Block-extend the active range, and let new range be the result.
    let new_range = selection.expect_active_range(cx).block_extend(cx, document);

    // Step 6. If mode is "enable", then let lists to convert consist of every editable HTML element
    // with local name other tag name that is contained in new range, and for every list in lists to
    // convert:
    if is_enabling {
        let lists = new_range.all_contained_nodes(cx, |cx, node| {
            other.is(node) && node.is_editable(cx)
        });
        for list in lists {
            // Step 6.1. If list's previousSibling or nextSibling is an editable HTML element with
            // local name tag name:
            let has_neighbour = [list.GetPreviousSibling(), list.GetNextSibling()]
                .into_iter()
                .flatten()
                .any(|sibling| kind.is(&sibling) && sibling.is_editable(cx));
            let children: Vec<_> = list.children().collect();
            if has_neighbour && !children.is_empty() {
                // Step 6.1.1. Let children be list's children.
                // Step 6.1.2. Record the values of children, and let values be the result.
                let values = record_the_values(cx, children.clone());
                // Step 6.1.3. Split the parent of children.
                split(cx, &children);
                // Step 6.1.4. Wrap children, with sibling criteria returning true for an HTML
                // element with local name tag name and false otherwise.
                wrap_node_list(
                    cx,
                    children.into(),
                    |_, sibling| kind.is(sibling),
                    |_| None,
                );
                // Step 6.1.5. Restore the values from values.
                restore_the_values(cx, values);
            } else if let Some(element) = list.downcast::<Element>() {
                // Step 6.2. Otherwise, set the tag name of list to tag name.
                element.set_the_tag_name(cx, kind.tag());
            }
        }
    }

    // Step 7. Let node list be a list of nodes, initially empty.
    // Step 8. Find the nodes.
    let mut node_list = nodes_for_lists(cx, &new_range);
    // Step 9. If mode is "enable", remove from node list any ol or ul whose parent is not also an ol
    // or ul.
    if is_enabling {
        node_list.retain(|node| {
            !is_list(node) || node.GetParentNode().is_some_and(|parent| is_list(&parent))
        });
    }
    let mut node_list = VecDeque::from(node_list);

    // Step 10. If mode is "disable", then while node list is not empty:
    if !is_enabling {
        while let Some(first) = node_list.pop_front() {
            // Step 10.3. If the first member of sublist is an HTML element with local name tag name,
            // outdent it and continue this loop from the beginning.
            if kind.is(&first) {
                outdent(cx, document, &first);
                continue;
            }
            // Step 10.1. Let sublist be an empty list of nodes.
            // Step 10.2. Remove the first member from node list and append it to sublist.
            // Step 10.4. While the first member of node list is the nextSibling of the last member of
            // sublist and is not an HTML element with local name tag name, remove the first member
            // from node list and append it to sublist.
            let mut sublist = vec![first];
            while let Some(next) = node_list
                .pop_front_if(|node| is_next_of(node, sublist.last()) && !kind.is(node))
            {
                sublist.push(next);
            }
            // Step 10.5. Record the values of sublist, and let values be the result.
            let values = record_the_values(cx, sublist.clone());
            // Step 10.6. Split the parent of sublist.
            split(cx, &sublist);
            // Step 10.7. Fix disallowed ancestors of each member of sublist.
            for node in &sublist {
                node.fix_disallowed_ancestors(cx, document);
            }
            // Step 10.8. Restore the values from values.
            restore_the_values(cx, values);
        }
        return true;
    }

    // Step 11. Otherwise, while node list is not empty:
    while !node_list.is_empty() {
        // Step 11.1. Let sublist be an empty list of nodes.
        let mut sublist: Vec<DomRoot<Node>> = vec![];
        // Step 11.2. While either sublist is empty, or node list is not empty and its first member is
        // the nextSibling of sublist's last member:
        while let Some(first) = node_list
            .pop_front_if(|node| sublist.is_empty() || is_next_of(node, sublist.last()))
        {
            let name = first
                .downcast::<HTMLElement>()
                .map(|element| element.local_name().to_owned())
                .unwrap_or_default();
            match name.as_str() {
                // Step 11.2.1. If node list's first member is a p or div, set its tag name to "li",
                // and append the result to sublist. Remove the first member from node list.
                "p" | "div" => {
                    if let Some(element) = first.downcast::<Element>() {
                        sublist.push(element.set_the_tag_name(cx, "li"));
                    }
                },
                // Step 11.2.2. Otherwise, if the first member of node list is an li or ol or ul,
                // remove it from node list and append it to sublist.
                "li" | "ol" | "ul" => sublist.push(first),
                // Step 11.2.3. Otherwise:
                _ => {
                    // Step 11.2.3.1. Let nodes to wrap be a list of nodes, initially empty.
                    let mut nodes_to_wrap = VecDeque::from([first]);
                    // Step 11.2.3.2. While node list's first member is the nextSibling of nodes to
                    // wrap's last member and is an inline node, and the last member of nodes to wrap
                    // is an inline node other than a br, move it to nodes to wrap.
                    while let Some(last) = nodes_to_wrap.back() &&
                        last.is_inline_node(cx) &&
                        !last.is::<HTMLBRElement>() &&
                        let Some(next) = node_list.pop_front_if(|node| {
                            is_next_of(node, nodes_to_wrap.back()) && node.is_inline_node(cx)
                        })
                    {
                        nodes_to_wrap.push_back(next);
                    }
                    // Step 11.2.3.3. Wrap nodes to wrap, with new parent instructions returning the
                    // result of calling createElement("li") on the context object. Append the result
                    // to sublist.
                    if let Some(item) = wrap_node_list(
                        cx,
                        nodes_to_wrap,
                        |_, _| false,
                        |cx| Some(DomRoot::upcast(document.create_element(cx, "li"))),
                    ) {
                        sublist.push(item);
                    }
                },
            }
        }

        // Step 11.3. If sublist's first member's parent is an HTML element with local name tag name,
        // or if every member of sublist is an ol or ul, continue this loop from the beginning.
        let Some(parent) = sublist.first().and_then(|first| first.GetParentNode()) else {
            continue;
        };
        if kind.is(&parent) || sublist.iter().all(|node| is_list(node)) {
            continue;
        }

        // Step 11.4. If sublist's first member's parent is an HTML element with local name other tag
        // name:
        if other.is(&parent) {
            // Step 11.4.1. Record the values of sublist, and let values be the result.
            let values = record_the_values(cx, sublist.clone());
            // Step 11.4.2. Split the parent of sublist.
            split(cx, &sublist);
            // Step 11.4.3. Wrap sublist, with sibling criteria returning true for an HTML element with
            // local name tag name and false otherwise, and new parent instructions returning the
            // result of calling createElement(tag name) on the context object.
            wrap_node_list(
                cx,
                sublist.into(),
                |_, sibling| kind.is(sibling),
                |cx| Some(DomRoot::upcast(document.create_element(cx, kind.tag()))),
            );
            // Step 11.4.4. Restore the values from values.
            restore_the_values(cx, values);
            // Step 11.4.5. Continue this loop from the beginning.
            continue;
        }

        // Step 11.5. Wrap sublist, with sibling criteria returning true for an HTML element with local
        // name tag name and false otherwise, and new parent instructions being the following:
        let wrapped = wrap_node_list(
            cx,
            sublist.into(),
            |_, sibling| kind.is(sibling),
            |cx| {
                // Step 11.5.1. If sublist's first member's parent is not an editable simple indentation
                // element, or sublist's first member's parent's previousSibling is not an editable HTML
                // element with local name tag name, call createElement(tag name) on the context object
                // and return the result.
                // Step 11.5.2. Let list be sublist's first member's parent's previousSibling.
                let list = parent
                    .downcast::<Element>()
                    .is_some_and(|element| element.is_simple_indentation_element())
                    .then(|| parent.GetPreviousSibling())
                    .flatten()
                    .filter(|list| {
                        kind.is(list) && list.is_editable(cx) && parent.is_editable(cx)
                    });
                let Some(list) = list else {
                    return Some(DomRoot::upcast(document.create_element(cx, kind.tag())));
                };
                // Step 11.5.3. Normalize sublists of list's lastChild.
                if let Some(last) = list.GetLastChild() {
                    last.normalize_sublists(cx);
                }
                // Step 11.5.4. If list's lastChild is not an editable HTML element with local name tag
                // name, call createElement(tag name) on the context object, and append the result as
                // the last child of list.
                if !list
                    .GetLastChild()
                    .is_some_and(|last| kind.is(&last) && last.is_editable(cx))
                {
                    let sublist = document.create_element(cx, kind.tag());
                    let _ = list.AppendChild(cx, sublist.upcast());
                }
                // Step 11.5.5. Return the last child of list.
                list.GetLastChild()
            },
        );
        // Step 11.6. Fix disallowed ancestors of the previous step's result.
        if let Some(wrapped) = wrapped {
            wrapped.fix_disallowed_ancestors(cx, document);
        }
    }
    true
}

fn is_next_of(node: &Node, last: Option<&DomRoot<Node>>) -> bool {
    last.and_then(|last| last.GetNextSibling())
        .is_some_and(|next| *next == *node)
}

fn split(cx: &mut JSContext, nodes: &[DomRoot<Node>]) {
    let nodes: Vec<&Node> = nodes.iter().map(|node| &**node).collect();
    split_the_parent(cx, &nodes);
}
