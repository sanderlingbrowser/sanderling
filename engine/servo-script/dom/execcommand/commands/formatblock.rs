/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: The command `formatBlock`, which Servo lacks.

use std::collections::VecDeque;

use js::context::JSContext;
use script_bindings::inheritance::Castable;
use script_bindings::str::DOMString;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::contenteditable::node::{
    NodeOrString, is_allowed_child, record_the_values, restore_the_values, split_the_parent,
    wrap_node_list,
};
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;
use crate::dom::selection::Selection;

/// <https://w3c.github.io/editing/docs/execCommand/#formattable-block-name>
///
/// The specification lacks the newer names and `blockquote`, which other browsers take too.
const FORMATTABLE_BLOCK_NAMES: [&str; 21] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "div",
    "dt",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "main",
    "nav",
    "p",
    "pre",
    "section",
];

fn is_formattable_block(node: &Node) -> bool {
    node.downcast::<HTMLElement>()
        .is_some_and(|element| FORMATTABLE_BLOCK_NAMES.contains(&element.local_name()))
}

fn is_line(node: &Node) -> bool {
    node.is_single_line_container() || is_formattable_block(node)
}

fn has_prohibited_paragraph_child(node: &Node) -> bool {
    node.traverse_preorder(ShadowIncluding::No)
        .skip(1)
        .any(|descendant| descendant.is_prohibited_paragraph_child())
}

/// The name of the block that a node is in, as the value and the indeterminacy of the command need it.
fn block_name_of(cx: &mut JSContext, node: &Node) -> String {
    // While node's parent is editable and in the same editing host as node, and node is not an HTML
    // element whose local name is a formattable block name, set node to its parent.
    let mut node = DomRoot::from_ref(node);
    while !is_formattable_block(&node) &&
        let Some(parent) = node.GetParentNode() &&
        parent.is_editable(cx) &&
        parent.same_editing_host(&node)
    {
        node = parent;
    }
    // If node is an editable HTML element whose local name is a formattable block name, and node is
    // not the ancestor of a prohibited paragraph child, return node's local name.
    if is_formattable_block(&node) &&
        node.is_editable(cx) &&
        !has_prohibited_paragraph_child(&node) &&
        let Some(element) = node.downcast::<HTMLElement>()
    {
        return element.local_name().to_owned();
    }
    String::new()
}

pub(crate) fn is_format_block_indeterminate(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
) -> bool {
    let Some(range) = selection.active_range(cx) else {
        return false;
    };
    let nodes = range.block_extend(cx, document).visible_editable_leaves(cx);
    let mut names = nodes.iter().map(|node| block_name_of(cx, node));
    let first = names.next();
    names.any(|name| Some(&name) != first.as_ref())
}

pub(crate) fn value_for_format_block_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
) -> DOMString {
    let Some(range) = selection.active_range(cx) else {
        return DOMString::new();
    };
    let nodes = range.block_extend(cx, document).visible_editable_leaves(cx);
    nodes
        .first()
        .map(|node| block_name_of(cx, node).into())
        .unwrap_or_default()
}

/// <https://w3c.github.io/editing/docs/execCommand/#the-formatblock-command>
pub(crate) fn execute_format_block_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    value: DOMString,
) -> bool {
    // Step 1. If value begins with a "<" character and ends with a ">" character, remove the first
    // and last characters from it.
    // Step 2. Let value be converted to ASCII lowercase.
    let value = {
        let value = value.str();
        value
            .strip_prefix('<')
            .and_then(|value| value.strip_suffix('>'))
            .unwrap_or(&value)
            .to_ascii_lowercase()
    };
    // Step 3. If value is not a formattable block name, return false.
    if !FORMATTABLE_BLOCK_NAMES.contains(&value.as_str()) {
        return false;
    }

    // Step 4. Block-extend the active range, and let new range be the result.
    let new_range = selection.expect_active_range(cx).block_extend(cx, document);

    // Step 5. Let node list be an empty list of nodes.
    // Step 6. For each node node contained in new range, append node to node list if it is editable,
    // the last member of original node list (if any) is not an ancestor of node, node is either a
    // non-list single-line container or an allowed child of "p" or a dd or dt, and node is not the
    // ancestor of a prohibited paragraph child.
    let node_list = new_range.outermost_contained_nodes(cx, |cx, node| {
        node.is_editable(cx) &&
            (is_formattable_block(node) ||
                node.downcast::<Element>()
                    .is_some_and(|element| element.is_non_list_single_line_container()) ||
                is_allowed_child(
                    NodeOrString::from_node(node, cx.no_gc()),
                    NodeOrString::String("p".to_owned()),
                )) &&
            !has_prohibited_paragraph_child(node)
    });

    // Step 7. Record the values of node list, and let values be the result.
    let values = record_the_values(cx, node_list.clone());

    // Step 8. For each node in node list, while node is the descendant of an editable HTML element in
    // the same editing host, whose local name is a formattable block name, and which is not the
    // ancestor of a prohibited paragraph child, split the parent of the one-node list consisting of
    // node.
    for node in &node_list {
        while node.ancestors().any(|ancestor| {
            is_formattable_block(&ancestor) &&
                ancestor.same_editing_host(node) &&
                ancestor.is_editable(cx) &&
                !has_prohibited_paragraph_child(&ancestor)
        }) {
            let parent = node.GetParentNode();
            split_the_parent(cx, &[node]);
            if node.GetParentNode() == parent {
                break;
            }
        }
    }

    // Step 9. Restore the values from values.
    restore_the_values(cx, values);

    // Step 10. While node list is not empty:
    let mut node_list = VecDeque::from(node_list);
    while let Some(first) = node_list.pop_front() {
        let sublist = if is_line(&first) {
            // Step 10.1. If the first member of node list is a single-line container:
            // Step 10.1.1. Let sublist be the children of the first member of node list.
            let sublist: Vec<_> = first.children().collect();
            // Step 10.1.2. Record the values of sublist, and let values be the result.
            let values = record_the_values(cx, sublist.clone());
            // Step 10.1.3. Remove the first member of node list from its parent, preserving its
            // descendants.
            if first.GetParentNode().is_some() {
                first.remove_preserving_its_descendants(cx);
            }
            // Step 10.1.4. Restore the values from values.
            restore_the_values(cx, values);
            // Step 10.1.5. Remove the first member from node list.
            VecDeque::from(sublist)
        } else {
            // Step 10.2. Otherwise:
            // Step 10.2.1. Let sublist be an empty list of nodes.
            // Step 10.2.2. Remove the first member of node list and append it to sublist.
            let mut sublist = VecDeque::from([first]);
            // Step 10.2.3. While the first member of node list is the nextSibling of the last member
            // of sublist, and is not a single-line container, and the last member of sublist is not
            // a br, remove the first member of node list and append it to sublist.
            while let Some(next) = node_list.pop_front_if(|node| {
                sublist.back().is_some_and(|last| {
                    !last.is::<HTMLBRElement>() && last.GetNextSibling().as_ref() == Some(&*node)
                }) && !is_line(node)
            }) {
                sublist.push_back(next);
            }
            sublist
        };
        if sublist.is_empty() {
            continue;
        }

        // Step 10.3. Wrap sublist. If value is "div" or "p", sibling criteria returns false;
        // otherwise it returns true for an HTML element with local name value and no attributes, and
        // false otherwise. New parent instructions return the result of running createElement(value)
        // on the context object. Then fix disallowed ancestors of the result.
        let wrapped = wrap_node_list(
            cx,
            sublist,
            |_, sibling| {
                value != "div" &&
                    value != "p" &&
                    sibling.downcast::<HTMLElement>().is_some_and(|element| {
                        element.local_name() == value &&
                            element.upcast::<Element>().attrs().borrow().is_empty()
                    })
            },
            |cx| Some(DomRoot::upcast(document.create_element(cx, &value))),
        );
        if let Some(wrapped) = wrapped {
            wrapped.fix_disallowed_ancestors(cx, document);
        }
    }
    // Step 11. Return true.
    true
}
