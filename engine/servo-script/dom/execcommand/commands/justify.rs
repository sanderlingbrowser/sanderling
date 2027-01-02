/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: The commands `justifyCenter`, `justifyFull`, `justifyLeft` and `justifyRight`, which
//! Servo lacks.

use std::collections::VecDeque;

use html5ever::local_name;
use js::context::JSContext;
use script_bindings::inheritance::Castable;
use script_bindings::str::DOMString;
use style::properties::{LonghandId, PropertyDeclarationId};
use style::values::computed::Display;
use style::values::specified::text::TextAlignKeyword;

use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::contenteditable::node::{
    NodeOrString, is_allowed_child, node_matches_local_name, wrap_node_list,
};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::selection::Selection;

/// <https://w3c.github.io/editing/docs/execCommand/#alignment-value>
fn alignment_value(cx: &mut JSContext, node: &Node) -> &'static str {
    // Step 1. While node is neither null nor an Element, or it is an Element but its "display"
    // property has resolved value "inline" or "none", set node to its parent.
    for ancestor in node.inclusive_ancestors(ShadowIncluding::No) {
        let Some(element) = ancestor.downcast::<Element>() else {
            continue;
        };
        let Some(style) = element.style(cx) else {
            continue;
        };
        let display = style.get_box().display;
        if display == Display::Inline || display.is_none() {
            continue;
        }
        // Step 3. Resolve "start" and "end" with the directionality of node.
        // Step 4. Return the value if it is "center", "justify", "left" or "right".
        let is_right_to_left = || element.directionality() == "rtl";
        return match style.get_inherited_text().text_align {
            TextAlignKeyword::Start if is_right_to_left() => "right",
            TextAlignKeyword::End if !is_right_to_left() => "right",
            TextAlignKeyword::Right | TextAlignKeyword::MozRight => "right",
            TextAlignKeyword::Center | TextAlignKeyword::MozCenter => "center",
            TextAlignKeyword::Justify => "justify",
            _ => "left",
        };
    }
    // Step 2. If node is not an Element, return "left".
    "left"
}

/// The visible editable nodes without children in the lines of the selection.
fn nodes_in_lines(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
) -> Option<Vec<DomRoot<Node>>> {
    let range = selection.active_range(cx)?;
    Some(range.block_extend(cx, document).visible_editable_leaves(cx))
}

pub(crate) fn is_justify_indeterminate(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    alignment: &str,
) -> bool {
    let mut some = false;
    let mut others = false;
    for node in nodes_in_lines(cx, document, selection).unwrap_or_default() {
        if alignment_value(cx, &node) == alignment {
            some = true;
        } else {
            others = true;
        }
    }
    some && others
}

pub(crate) fn state_for_justify_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    alignment: &str,
) -> bool {
    let nodes = nodes_in_lines(cx, document, selection).unwrap_or_default();
    !nodes.is_empty() &&
        nodes
            .iter()
            .all(|node| alignment_value(cx, node) == alignment)
}

pub(crate) fn value_for_justify_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
) -> DOMString {
    let Some(nodes) = nodes_in_lines(cx, document, selection) else {
        return DOMString::new();
    };
    DOMString::from_static(
        nodes
            .first()
            .map_or("left", |node| alignment_value(cx, node)),
    )
}

/// Whether the style attribute sets "text-align", and whether it sets nothing else.
fn text_align_in_style_attribute(element: &Element) -> Option<(TextAlignKeyword, bool)> {
    use style::properties::PropertyDeclaration;
    use style::values::specified::text::TextAlign;

    let style_attribute = element.style_attribute().borrow();
    let declarations = style_attribute.as_ref()?;
    let document = element.owner_document();
    let shared_lock = document.style_shared_author_lock();
    let read_lock = shared_lock.read();
    let style = declarations.read_with(&read_lock);
    let (declaration, _) = style.get(PropertyDeclarationId::Longhand(LonghandId::TextAlign))?;
    let value = match declaration {
        PropertyDeclaration::TextAlign(TextAlign::Keyword(value)) => *value,
        _ => TextAlignKeyword::Start,
    };
    Some((value, style.len() == 1))
}

/// Whether this is a `div` that does nothing but align its contents in this way.
fn is_only_for_alignment(node: &Node, alignment: &str) -> bool {
    let Some(element) = node
        .downcast::<Element>()
        .filter(|element| *element.local_name() == local_name!("div"))
    else {
        return false;
    };
    let attributes = element.attrs().borrow();
    attributes.iter().all(|attribute| {
        if *attribute.local_name() == local_name!("align") {
            attribute.value().eq_ignore_ascii_case(alignment)
        } else if *attribute.local_name() == local_name!("style") {
            text_align_in_style_attribute(element).is_some_and(|(value, is_only_one)| {
                is_only_one &&
                    matches!(
                        (value, alignment),
                        (TextAlignKeyword::Left, "left") |
                            (TextAlignKeyword::Right, "right") |
                            (TextAlignKeyword::Center, "center") |
                            (TextAlignKeyword::Justify, "justify")
                    )
            })
        } else {
            false
        }
    })
}

/// <https://w3c.github.io/editing/docs/execCommand/#justify-the-selection>
pub(crate) fn execute_justify_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    alignment: &'static str,
) -> bool {
    // Step 1. Block-extend the active range, and let new range be the result.
    let new_range = selection.expect_active_range(cx).block_extend(cx, document);

    // Step 2. Let element list be a list of all editable Elements contained in new range that either
    // has an "align" attribute, or has a style attribute that sets "text-align", or is a center.
    let element_list = new_range.all_contained_nodes(cx, |cx, node| {
        node.downcast::<Element>().is_some_and(|element| {
            *element.local_name() == local_name!("center") ||
                element.has_attribute(&local_name!("align")) ||
                text_align_in_style_attribute(element).is_some()
        }) && node.is_editable(cx)
    });

    // Step 3. For each element in element list:
    for node in element_list {
        let Some(element) = node.downcast::<Element>() else {
            continue;
        };
        // Step 3.1. Remove the "align" attribute.
        element.remove_attribute_by_name(cx, &local_name!("align"));
        // Step 3.2. Unset the CSS property "text-align" on element, if it's set by a style attribute.
        if text_align_in_style_attribute(element).is_some() &&
            let Some(html_element) = element.downcast::<HTMLElement>()
        {
            let _ = html_element
                .Style(cx)
                .RemoveProperty(cx, DOMString::from_static("text-align"));
        }
        if element.has_empty_style_attribute() {
            element.remove_attribute_by_name(cx, &local_name!("style"));
        }
        let has_attributes = !element.attrs().borrow().is_empty();
        if !has_attributes &&
            node_matches_local_name!(
                node,
                local_name!("div") | local_name!("span") | local_name!("center")
            )
        {
            // Step 3.3. If element is a div or span or center with no attributes, remove it,
            // preserving its descendants.
            if node.GetParentNode().is_some() {
                node.remove_preserving_its_descendants(cx);
            }
        } else if has_attributes && *element.local_name() == local_name!("center") {
            // Step 3.4. If element is a center with one or more attributes, set its tag name to "div".
            element.set_the_tag_name(cx, "div");
        }
    }

    // Step 4. Block-extend the active range, and let new range be the result.
    let new_range = selection.expect_active_range(cx).block_extend(cx, document);

    // Step 5. Let node list be a list of nodes, initially empty.
    // Step 6. For each node contained in new range, append node to node list if the last member of
    // node list (if any) is not an ancestor of node; node is editable; node is an allowed child of
    // "div"; and node's alignment value is not alignment.
    let node_list = new_range.outermost_contained_nodes(cx, |cx, node| {
        node.is_editable(cx) &&
            is_allowed_child(
                NodeOrString::from_node(node, cx.no_gc()),
                NodeOrString::String("div".to_owned()),
            ) &&
            alignment_value(cx, node) != alignment
    });

    // Step 7. While node list is not empty:
    let mut node_list = VecDeque::from(node_list);
    while let Some(first) = node_list.pop_front() {
        // Step 7.1. Let sublist be a list of nodes, initially empty.
        // Step 7.2. Remove the first member of node list and append it to sublist.
        // Step 7.3. While the first member of node list is the nextSibling of the last member of
        // sublist, remove it from node list and append it to sublist.
        let mut sublist = VecDeque::from([first]);
        while let Some(next) = node_list.pop_front_if(|node| {
            sublist.back().and_then(|last| last.GetNextSibling()).as_ref() == Some(&*node)
        }) {
            sublist.push_back(next);
        }

        // Step 7.4. Wrap sublist.
        wrap_node_list(
            cx,
            sublist,
            |_, sibling| is_only_for_alignment(sibling, alignment),
            |cx| {
                let new_parent = document.create_element(cx, "div");
                new_parent.set_string_attribute(
                    cx,
                    &local_name!("style"),
                    format!("text-align: {alignment};").into(),
                );
                Some(DomRoot::upcast(new_parent))
            },
        );
    }
    true
}
