/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: Servo does not have this command.

use html5ever::{local_name, ns};
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::inheritance::Castable;
use style::properties::{LonghandId, PropertyDeclarationId};

use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::clipboard::clean_html::BLOCKS;
use crate::dom::customelementregistry::RegistryState;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::commands::insertparagraph::execute_insert_paragraph_command;
use crate::dom::execcommand::contenteditable::node::{NodeOrString, is_allowed_child};
use crate::dom::execcommand::contenteditable::selection::SelectionDeletionStripWrappers;
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;
use crate::dom::selection::Selection;
use crate::dom::selection_range::RootedSelectionBoundary;
use crate::dom::servoparser::ServoParser;
use crate::dom::text::Text;

/// <https://w3c.github.io/editing/docs/execCommand/#the-inserthtml-command>
pub(crate) fn execute_insert_html_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    value: DOMString,
) -> bool {
    // Sanderling: The user pastes. Scripts mean exactly this place with theirs.
    if document.is_person_typing() {
        return paste(cx, document, selection, value);
    }
    selection.delete_the_selection(
        cx,
        document,
        Default::default(),
        SelectionDeletionStripWrappers::NoStrip,
        Default::default(),
    );
    let Some(range) = selection.active_range(cx) else {
        return true;
    };
    let node = range.start_container();
    if !node.is_editable_or_editing_host() {
        return true;
    }

    // Scripts in the result do not run, as with `innerHTML`.
    let Some(context) = node
        .inclusive_ancestors(ShadowIncluding::No)
        .find_map(DomRoot::downcast::<Element>)
    else {
        return true;
    };
    let Ok(fragment) = context.parse_fragment(value, cx) else {
        return false;
    };
    let Some(last) = fragment.upcast::<Node>().GetLastChild() else {
        return true;
    };

    // What only keeps a paragraph from being empty is not needed any more.
    if node.children_count() == 1 &&
        let Some(child) = node.children().next() &&
        child.is::<HTMLBRElement>()
    {
        child.remove_self(cx);
    }
    if range.InsertNode(cx, fragment.upcast()).is_err() {
        return false;
    }
    if let Some(parent) = last.GetParentNode() {
        let after = last.index() + 1;
        selection.collapse_to_dom_position(
            cx,
            &RootedSelectionBoundary::new_with_utf16_offset(parent, after),
        );
    }
    true
}

/// Whether paragraphs can be put in where the selection begins. If not, as in a `<p>` that is edited
/// by itself or in a `<pre>`, only text can.
pub(crate) fn can_paste_html(cx: &mut JSContext, selection: &Selection) -> bool {
    let Some(range) = selection.active_range(cx) else {
        return false;
    };
    let node = range.start_container();
    let Some(host) = node.editing_host_of() else {
        return false;
    };
    let is_allowed = is_allowed_child(
        NodeOrString::String("div".to_owned()),
        NodeOrString::from_node(&host, cx.no_gc()),
    );
    is_allowed &&
        !host.is_inline_node(cx) &&
        !node
            .inclusive_ancestors(ShadowIncluding::No)
            .any(|ancestor| name(&ancestor) == "pre")
}

fn name(node: &Node) -> String {
    node.downcast::<Element>()
        .map(|element| element.local_name().to_string())
        .unwrap_or_default()
}

fn is_paragraph(node: &Node) -> bool {
    matches!(&*name(node), "p" | "div")
}

/// Whether a block has one line. All others, such as cells, hold blocks.
fn is_line(node: &Node) -> bool {
    matches!(
        &*name(node),
        "p" | "div" | "li" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "address"
    )
}

/// By the names, because nothing of this is in the page yet.
fn is_block(node: &Node) -> bool {
    BLOCKS.contains(&&*name(node))
}

/// Whether there is nothing in a block but what keeps it open.
fn is_empty(node: &Node) -> bool {
    let mut breaks = 0;
    for node in node.traverse_preorder(ShadowIncluding::No) {
        if let Some(text) = node.downcast::<CharacterData>() {
            let is_space = |character: char| character.is_ascii_whitespace();
            if node.is::<Text>() && !text.data().chars().all(is_space) {
                return false;
            }
        } else if node.is::<HTMLBRElement>() {
            breaks += 1;
        } else if matches!(
            &*name(&node),
            "img" | "hr" | "table" | "input" | "video" | "canvas" | "iframe" | "object" | "svg"
        ) {
            return false;
        }
    }
    breaks < 2
}

/// Puts the children of `from` into `parent` before `before`.
fn move_children(cx: &mut JSContext, from: &Node, parent: &Node, before: Option<&Node>) {
    while let Some(child) = from.GetFirstChild() {
        if parent.InsertBefore(cx, &child, before).is_err() {
            return;
        }
    }
}

/// Makes blocks of all that is in `fragment`, and takes away what is only around several of them.
fn into_blocks(cx: &mut JSContext, document: &Document, fragment: &Node) -> Vec<DomRoot<Node>> {
    let mut next = fragment.GetFirstChild();
    while let Some(node) = next {
        let holds_blocks = node.children().any(|child| is_block(&child));
        let is_around = matches!(
            &*name(&node),
            "div" | "section" | "article" | "main" | "header" | "footer" | "aside" | "nav" |
                "center" | "address" | "span" | "font" | "b" | "strong" | "i" | "em" | "u" | "a"
        );
        if is_around && holds_blocks {
            let first = node.GetFirstChild();
            move_children(cx, &node, fragment, Some(&node));
            node.remove_self(cx);
            next = first;
        } else {
            next = node.GetNextSibling();
        }
    }

    let mut blocks = vec![];
    let mut line: Option<DomRoot<Node>> = None;
    let mut next = fragment.GetFirstChild();
    while let Some(node) = next {
        next = node.GetNextSibling();
        if is_block(&node) {
            line = None;
            blocks.push(node);
            continue;
        }
        let is_space = node
            .downcast::<CharacterData>()
            .is_some_and(|text| text.data().trim_matches(' ').is_empty());
        if line.is_none() && is_space {
            node.remove_self(cx);
            continue;
        }
        // A line break ends the line, as the paragraphs do. An empty line has one in it.
        let paragraph = line.take().unwrap_or_else(|| {
            let tag = document.default_single_line_container_name();
            let paragraph = DomRoot::upcast::<Node>(document.create_element(cx, tag.str()));
            let _ = fragment.InsertBefore(cx, &paragraph, Some(&node));
            blocks.push(paragraph.clone());
            paragraph
        });
        if node.is::<HTMLBRElement>() && paragraph.GetFirstChild().is_some() {
            node.remove_self(cx);
        } else {
            let is_break = node.is::<HTMLBRElement>();
            let _ = paragraph.AppendChild(cx, &node);
            if !is_break {
                line = Some(paragraph);
            }
        }
    }
    blocks
}

/// Takes the place of `line` for its content in another line. A look that all of it has goes along.
fn into_inline(cx: &mut JSContext, document: &Document, line: &Node) -> Vec<DomRoot<Node>> {
    let style = line
        .downcast::<Element>()
        .map(|element| element.get_string_attribute(&local_name!("style")))
        .filter(|style| {
            let style = style.str();
            ["font", "color", "background", "decoration"]
                .iter()
                .any(|part| style.contains(part))
        });
    let Some(style) = style else {
        return line.children().collect();
    };
    let span = document.create_element(cx, "span");
    span.set_string_attribute(cx, &local_name!("style"), style);
    let span = DomRoot::upcast::<Node>(span);
    move_children(cx, line, &span, None);
    vec![span]
}

/// Takes from the styles in `fragment` what the text around the caret looks like anyway.
fn leave_out_what_is_around(cx: &mut JSContext, caret: &Node, fragment: &Node) {
    let Some(around) = caret
        .inclusive_ancestors(ShadowIncluding::No)
        .find_map(DomRoot::downcast::<Element>)
    else {
        return;
    };
    let Some(style) = around.style(cx) else {
        return;
    };
    let value = |property| style.computed_value_to_string(PropertyDeclarationId::Longhand(property));
    let mut known = vec![
        ("color", value(LonghandId::Color)),
        ("font-family", value(LonghandId::FontFamily)),
        ("font-size", value(LonghandId::FontSize)),
        ("font-style", value(LonghandId::FontStyle)),
        ("font-weight", value(LonghandId::FontWeight)),
    ];
    let background = around
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::No)
        .filter_map(DomRoot::downcast::<Element>)
        .filter_map(|element| element.style_without_reflow())
        .map(|style| {
            style.computed_value_to_string(PropertyDeclarationId::Longhand(
                LonghandId::BackgroundColor,
            ))
        })
        .find(|color| color != "rgba(0, 0, 0, 0)");
    if let Some(background) = background {
        known.push(("background-color", background));
    }

    let has = |element: &Element, property: &str| {
        let style = element.get_string_attribute(&local_name!("style"));
        let style = style.str();
        style
            .split(';')
            .filter_map(|part| part.split_once(':'))
            .any(|(name, _)| name.trim() == property)
    };
    let elements: Vec<DomRoot<Element>> = fragment
        .traverse_preorder(ShadowIncluding::No)
        .filter_map(DomRoot::downcast::<Element>)
        .filter(|element| element.has_attribute(&local_name!("style")))
        .collect();
    for element in elements {
        // Others have a look of their own, such as headings.
        if !matches!(
            &**element.local_name(),
            "p" | "div" | "span" | "font" | "ul" | "ol" | "li" | "table" | "h1" | "h2" | "h3" | "h4" |
                "h5" | "h6"
        ) {
            continue;
        }
        let is_heading = element.local_name().starts_with('h');
        let style = element.get_string_attribute(&local_name!("style"));
        let style = style.str().to_string();
        let mut kept = vec![];
        for part in style.split(';').map(str::trim).filter(|part| !part.is_empty()) {
            let is_around = part.split_once(':').is_some_and(|(name, value)| {
                known
                    .iter()
                    .any(|(known, around)| *known == name && around == value.trim()) &&
                    !(is_heading && matches!(name, "font-size" | "font-weight")) &&
                    !element
                        .upcast::<Node>()
                        .ancestors()
                        .filter_map(DomRoot::downcast::<Element>)
                        .any(|ancestor| {
                            has(&ancestor, name) ||
                                matches!(&**ancestor.local_name(), "a" | "b" | "strong" | "i" | "em")
                        })
            });
            if !is_around {
                kept.push(part);
            }
        }
        if kept.is_empty() {
            element.remove_attribute(cx, &ns!(), &local_name!("style"));
            let node = element.upcast::<Node>();
            if *element.local_name() == local_name!("span") &&
                element.attrs().borrow().is_empty() &&
                let Some(parent) = node.GetParentNode()
            {
                move_children(cx, node, &parent, Some(node));
                node.remove_self(cx);
            }
        } else {
            let style = DOMString::from(format!("{};", kept.join("; ")));
            element.set_string_attribute(cx, &local_name!("style"), style);
        }
    }
}

/// The caret goes behind this.
fn end_of(node: &Node) -> Option<RootedSelectionBoundary> {
    let mut node = DomRoot::from_ref(node);
    // What is typed next does not belong to a link.
    while !node.is::<HTMLAnchorElement>() &&
        let Some(last) = node.children().last()
    {
        node = last;
    }
    if node.is::<Text>() || is_line(&node) {
        let length = node.len();
        return Some(RootedSelectionBoundary::new_with_utf16_offset(node, length));
    }
    let parent = node.GetParentNode()?;
    let is_open_line = node.is::<HTMLBRElement>() && parent.children_count() == 1;
    let place = node.index() + !is_open_line as u32;
    Some(RootedSelectionBoundary::new_with_utf16_offset(parent, place))
}

/// Puts HTML that is clean already where the user types. The first and the last paragraph join the
/// text around them, as in other browsers.
fn paste(cx: &mut JSContext, document: &Document, selection: &Selection, html: DOMString) -> bool {
    selection.delete_the_selection(
        cx,
        document,
        Default::default(),
        Default::default(),
        Default::default(),
    );
    let range = selection.expect_active_range(cx);
    let node = range.start_container();
    let Some(host) = node.editing_host_of() else {
        return true;
    };
    // What the page itself has around it changes nothing about how this is read.
    let context = document.create_element(cx, "div");
    let nodes: Vec<DomRoot<Node>> =
        ServoParser::parse_html_fragment(cx, &context, html, false, &RegistryState::OfDocument)
            .collect();
    let fragment = document.CreateDocumentFragment(cx);
    let fragment = fragment.upcast::<Node>();
    for node in &nodes {
        let _ = fragment.AppendChild(cx, node);
    }
    leave_out_what_is_around(cx, &node, fragment);
    let has_blocks = fragment
        .traverse_preorder(ShadowIncluding::No)
        .any(|node| is_block(&node));
    let mut pieces = match has_blocks {
        true => into_blocks(cx, document, fragment),
        false => fragment.children().collect(),
    };
    let Some(first) = pieces.first().cloned() else {
        return true;
    };

    let mut block = None;
    for ancestor in node.inclusive_ancestors(ShadowIncluding::No) {
        if ancestor == host || ancestor.is_block_node(cx) {
            block = Some(ancestor);
            break;
        }
    }
    let Some(block) = block else {
        return true;
    };
    let was_empty = is_empty(&block);

    // Only a part of a line.
    let is_one_line = pieces.len() == 1 && (is_paragraph(&first) || is_line(&first) && !was_empty);
    if !has_blocks || is_one_line {
        if has_blocks {
            pieces = into_inline(cx, document, &first);
        }
        let Some(last) = pieces.last().cloned() else {
            return true;
        };
        let line = document.CreateDocumentFragment(cx);
        for piece in &pieces {
            let _ = line.upcast::<Node>().AppendChild(cx, piece);
        }
        // What only keeps a paragraph from being empty is not needed any more.
        if was_empty &&
            let Some(br) = block
                .traverse_preorder(ShadowIncluding::No)
                .find(|node| node.is::<HTMLBRElement>())
        {
            br.remove_self(cx);
        }
        if selection
            .expect_active_range(cx)
            .InsertNode(cx, line.upcast())
            .is_err()
        {
            return false;
        }
        if let Some(end) = end_of(&last) {
            selection.collapse_to_dom_position(cx, &end);
        }
        return true;
    }

    // The line that comes behind what is pasted. In an empty one, or in something that holds blocks,
    // there is no need to split anything.
    let mut line_before = None;
    let (parent, behind) = if was_empty && (block == host || !is_line(&block)) {
        while let Some(child) = block.GetFirstChild() {
            child.remove_self(cx);
        }
        (block, None)
    } else {
        if !was_empty {
            execute_insert_paragraph_command(cx, document, selection);
        }
        let node = selection.expect_active_range(cx).start_container();
        let line = node
            .inclusive_ancestors(ShadowIncluding::No)
            .take_while(|ancestor| *ancestor != host)
            .find(|ancestor| is_line(ancestor));
        let Some(line) = line else {
            return true;
        };
        let Some(parent) = line.GetParentNode() else {
            return true;
        };
        if !was_empty {
            line_before = line.GetPreviousSibling().filter(|before| is_line(before));
        }
        (parent, Some(line))
    };

    let mut last = None;
    if let Some(before) = &line_before &&
        is_paragraph(&first) &&
        !is_empty(before)
    {
        pieces.remove(0);
        for piece in into_inline(cx, document, &first) {
            let _ = before.AppendChild(cx, &piece);
        }
        last = Some(before.clone());
    } else if let Some(before) = line_before.filter(|before| is_empty(before)) {
        before.remove_self(cx);
    }
    // The last paragraph joins what was behind the caret.
    let mut end = None;
    if let Some(behind) = &behind &&
        pieces.last().is_some_and(|piece| is_paragraph(piece)) &&
        !is_empty(behind) &&
        let Some(piece) = pieces.pop()
    {
        let inner = into_inline(cx, document, &piece);
        let before = behind.GetFirstChild();
        for piece in &inner {
            let _ = behind.InsertBefore(cx, piece, before.as_deref());
        }
        end = inner.last().and_then(|last| end_of(last));
    }
    let is_in_list = matches!(&*name(&parent), "ul" | "ol");
    for piece in pieces {
        if is_in_list && matches!(&*name(&piece), "ul" | "ol") {
            last = piece.children().last().or(last);
            move_children(cx, &piece, &parent, behind.as_deref());
            continue;
        }
        let piece = if is_in_list && name(&piece) != "li" {
            let item = DomRoot::upcast::<Node>(document.create_element(cx, "li"));
            if is_paragraph(&piece) {
                move_children(cx, &piece, &item, None);
            } else {
                let _ = item.AppendChild(cx, &piece);
            }
            item
        } else {
            piece
        };
        if parent.InsertBefore(cx, &piece, behind.as_deref()).is_err() {
            return true;
        }
        last = Some(piece);
    }
    // An empty line is left only where one could not type otherwise.
    let needs_line = last
        .as_ref()
        .is_some_and(|last| matches!(&*name(last), "hr" | "table" | "pre" | "figure"));
    match behind {
        Some(behind) if is_empty(&behind) && !needs_line => behind.remove_self(cx),
        Some(behind) if end.is_none() && (needs_line || last.is_none()) => {
            end = Some(RootedSelectionBoundary::new_with_utf16_offset(behind, 0));
        },
        _ => {},
    }
    if let Some(end) = end.or_else(|| last.and_then(|last| end_of(&last))) {
        selection.collapse_to_dom_position(cx, &end);
    }
    true
}
