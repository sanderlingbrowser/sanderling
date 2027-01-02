/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use html5ever::local_name;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::CharacterDataBinding::CharacterDataMethods;
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::codegen::GenericBindings::SelectionBinding::SelectionMethods;
use script_bindings::inheritance::Castable;

use crate::dom::Node;
use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::basecommand::CommandName;
use crate::dom::execcommand::commands::insertlinebreak::execute_insert_line_break_command;
use crate::dom::execcommand::commands::insertparagraph::execute_insert_paragraph_command;
use crate::dom::execcommand::contenteditable::selection::SelectionDeletionStripWrappers;
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::selection::Selection;
use crate::dom::text::Text;

/// <https://w3c.github.io/editing/docs/execCommand/#the-inserttext-command>
pub(crate) fn execute_insert_text_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    value: DOMString,
) -> bool {
    let replaced_range = selection
        .expect_active_range(cx);
    let link = link_around(&replaced_range.start_container());
    // Scripts put their text where the selection is.
    let stays_in_link = link.is_some() &&
        (!document.is_person_typing() ||
            document.typing_in_link() ||
            (!replaced_range.collapsed() && link == link_around(&replaced_range.end_container())));

    // Step 1. Delete the selection, with strip wrappers false.
    selection.delete_the_selection(
        cx,
        document,
        Default::default(),
        SelectionDeletionStripWrappers::NoStrip,
        Default::default(),
    );

    // Step 2. If the active range's start node is neither editable nor an editing host, return true.
    let mut active_range = selection
        .expect_active_range(cx);
    if !active_range.start_container().is_editable_or_editing_host() {
        return true;
    }
    leave_atom(cx, selection);
    active_range = selection
        .expect_active_range(cx);

    // Sanderling: A text is inserted at once instead of character by character, which other browsers
    // do too. Only its lines are apart.
    // Step 3. If value's length is greater than one:
    if value.len_utf16().0 > 1 && value.str().contains('\n') {
        // Step 3.1. For each code unit el in value, take the action for the insertText command, with value equal to el.
        for line in value.str().split_inclusive('\n') {
            let text = line.trim_end_matches('\n');
            if !text.is_empty() {
                execute_insert_text_command(cx, document, selection, DOMString::from(text));
            }
            if text.len() < line.len() {
                execute_insert_text_command(cx, document, selection, DOMString::from("\n"));
            }
        }

        // Step 3.2. Return true.
        return true;
    }

    // Step 4. If value is the empty string, return true.
    if value.is_empty() {
        return true;
    }

    // Step 5. If value is a newline (U+000A), take the action for the insertParagraph command and return true.
    if value == "\n" {
        // Sanderling: Plain text has lines only.
        if active_range
            .start_container()
            .editing_host_of()
            .is_some_and(|host| host.is_in_plaintext_only_state())
        {
            execute_insert_line_break_command(cx, document, selection);
        } else {
            execute_insert_paragraph_command(cx, document, selection);
        }
        return true;
    }

    let value = if value.str().contains("  ") {
        DOMString::from(value.str().replace("  ", " \u{a0}"))
    } else {
        value
    };

    // Step 9. Record current overrides, and let overrides be the result.
    //
    // Sanderling: Done here already, as leaving a link moves the caret, which unsets them.
    let overrides = CommandName::record_current_overrides(document);

    if !stays_in_link {
        leave_link(cx, selection);
        active_range = selection
            .expect_active_range(cx);
    }

    // Step 6. Let node and offset be the active range's start node and offset.
    let mut node = active_range.start_container();
    let mut offset = active_range.start_offset();

    // Step 7. If node has a child whose index is offset − 1, and that child is a Text node, set node to that child, then set offset to node's length.
    if offset > 0 &&
        let Some(child) = node.children().nth((offset - 1) as usize) &&
        child.is::<Text>()
    {
        node = child;
        offset = node.len();
    }

    // Step 8. If node has a child whose index is offset, and that child is a Text node, set node to that child, then set offset to zero.
    if let Some(child) = node.children().nth((offset) as usize) &&
        child.is::<Text>()
    {
        node = child;
        offset = 0;
    }

    // Step 10. Call collapse(node, offset) on the context object's selection.
    if selection.Collapse(cx, Some(&node), offset).is_err() {
        unreachable!("Must always be able to collapse the selection");
    }

    // Step 11. Canonicalize whitespace at (node, offset).
    node.canonicalize_whitespace(cx, offset, Default::default());

    // Step 12. Let (node, offset) be the active range's start.
    active_range = selection
        .expect_active_range(cx);
    node = active_range.start_container();
    offset = active_range.start_offset();

    // Step 13. If node is a Text node:
    if let Some(node_as_text) = node.downcast::<Text>() {
        // Step 13.1. Call insertData(offset, value) on node.
        if node_as_text
            .upcast::<CharacterData>()
            .InsertData(cx, offset, value.clone())
            .is_err()
        {
            unreachable!("Must always be able to insert");
        }

        // Step 13.2. Call collapse(node, offset) on the context object's selection.
        if selection.Collapse(cx, Some(&node), offset).is_err() {
            unreachable!("Must always be able to collapse the selection.");
        }

        // Step 13.3. Call extend(node, offset + 1) on the context object's selection.
        // Note: We're doing this per UTF-8 character instead of per UTF-16 code unit.
        if selection
            .Extend(cx, &node, offset + value.len_utf16().0)
            .is_err()
        {
            unreachable!("Must always be able to extend the selection");
        }

        active_range = selection
            .expect_active_range(cx);
    }
    // Step 14. Otherwise:
    else {
        // Step 14.1. If node has only one child, which is a collapsed line break, remove its child from it.
        if node.children_count() == 1 &&
            let Some(child) = node.children().next() &&
            child.is_collapsed_line_break(cx)
        {
            child.remove_self(cx);
        }

        // Sanderling: Of two line breaks at the end of a paragraph, the second one is only there to
        // show the empty last line. Other browsers remove it too once there is text.
        if offset > 0 &&
            offset + 1 == node.children_count() &&
            let Some(last) = node.GetLastChild() &&
            last.is::<HTMLBRElement>() &&
            last.GetPreviousSibling()
                .is_some_and(|before| before.is::<HTMLBRElement>())
        {
            last.remove_self(cx);
        }

        // Step 14.2. Let text be the result of calling createTextNode(value) on the context object.
        let text = document.CreateTextNode(cx, value.clone());
        let text = text.upcast::<Node>();

        // Step 14.3. Call insertNode(text) on the active range.
        // Not every node can have children.
        if active_range.InsertNode(cx, text).is_err() {
            return false;
        }

        // Step 14.4. Call collapse(text, 0) on the context object's selection.
        if selection.Collapse(cx, Some(text), 0).is_err() {
            unreachable!("Must always be able to collapse the selection");
        }

        // Step 14.5. Call extend(text, 1) on the context object's selection.
        // Note: We're doing this per UTF-8 character instead of per UTF-16 code unit.
        if selection.Extend(cx, text, value.len_utf16().0).is_err() {
            unreachable!("Must always be able to extend the selection");
        }

        active_range = selection
            .expect_active_range(cx);
    }

    // Step 15. Restore states and values from overrides.
    active_range.restore_states_and_values(cx, selection, document, overrides);

    // Step 16. Canonicalize whitespace at the active range's start, with fix collapsed space false.
    active_range
        .start_container()
        .canonicalize_whitespace(cx, active_range.start_offset(), false);

    // Step 17. Canonicalize whitespace at the active range's end, with fix collapsed space false.
    active_range
        .end_container()
        .canonicalize_whitespace(cx, active_range.end_offset(), false);

    // Step 18. If value is a space character, autolink the active range's start.
    if value == " " {
        // TODO: Implement autolink.
    }

    // Step 19. Call collapseToEnd() on the context object's selection.
    if selection.CollapseToEnd(cx).is_err() {
        unreachable!("Must always be able to CollapseToEnd here.");
    }

    document.set_typing_in_link(stays_in_link);

    // Step 20. Return true.
    true
}

/// The editable link that `node` is in.
fn link_around(node: &Node) -> Option<DomRoot<Node>> {
    node.inclusive_ancestors(ShadowIncluding::No)
        .take_while(|ancestor| ancestor.is_editable_or_editing_host())
        .find(|ancestor| {
            ancestor.is::<HTMLAnchorElement>() &&
                ancestor
                    .downcast::<Element>()
                    .is_some_and(|element| element.has_attribute(&local_name!("href")))
        })
}

/// Sanderling: What is typed at the start or the end of a link does not become a part of it, as in
/// other browsers. Otherwise one could not go on writing after a link at the end of a paragraph.
/// The specification doesn't treat this.
fn leave_link(cx: &mut JSContext, selection: &Selection) {
    let Some(range) = selection.active_range(cx) else {
        return;
    };
    let node = range.start_container();
    let offset = range.start_offset();
    let Some(link) = link_around(&node) else {
        return;
    };
    // Of an empty link nothing would be left.
    if !link.is_editable(cx) || link.GetTextContent().is_none_or(|text| text.is_empty()) {
        return;
    }
    let Some(parent) = link.GetParentNode() else {
        return;
    };
    let mut is_at_start = offset == 0;
    let mut is_at_end = offset == node.len();
    let mut elements = vec![];
    for ancestor in node.inclusive_ancestors(ShadowIncluding::No) {
        if ancestor == link {
            break;
        }
        is_at_start &= ancestor.GetPreviousSibling().is_none();
        is_at_end &= ancestor.GetNextSibling().is_none();
        if ancestor.is::<Element>() {
            if !ancestor.is_inline_node(cx) {
                return;
            }
            elements.push(ancestor);
        }
    }
    if !is_at_start && !is_at_end {
        return;
    }
    // The formatting inside of the link goes on outside of it.
    let mut caret_node = parent.clone();
    let mut caret_offset = link.index() + u32::from(!is_at_start);
    for element in elements.iter().rev() {
        let Ok(copy) = element.CloneNode(cx, false) else {
            return;
        };
        if let Some(copy) = copy.downcast::<Element>() {
            copy.remove_attribute_by_name(cx, &local_name!("id"));
        }
        let is_inserted = if caret_node == parent {
            let before = if is_at_start {
                Some(link.clone())
            } else {
                link.GetNextSibling()
            };
            parent.InsertBefore(cx, &copy, before.as_deref()).is_ok()
        } else {
            caret_node.AppendChild(cx, &copy).is_ok()
        };
        if !is_inserted {
            break;
        }
        caret_node = copy;
        caret_offset = 0;
    }
    let _ = selection.Collapse(cx, Some(&caret_node), caret_offset);
}

/// Sanderling: Scripts can set the caret into an `<img>` or an `<input>`, where nothing can be
/// inserted. Other browsers insert it before the element.
pub(crate) fn leave_atom(cx: &mut JSContext, selection: &Selection) {
    let Some(range) = selection.active_range(cx) else {
        return;
    };
    let atom = range
        .start_container()
        .inclusive_ancestors(ShadowIncluding::No)
        .take_while(|ancestor| ancestor.is_editable(cx))
        .filter(|ancestor| {
            matches!(
                ancestor.downcast::<Element>().map(|element| &**element.local_name()),
                Some(
                    "area" |
                        "audio" |
                        "br" |
                        "canvas" |
                        "embed" |
                        "hr" |
                        "iframe" |
                        "img" |
                        "input" |
                        "meter" |
                        "object" |
                        "optgroup" |
                        "option" |
                        "progress" |
                        "select" |
                        "textarea" |
                        "video" |
                        "wbr"
                )
            )
        })
        .last();
    if let Some(atom) = atom &&
        let Some(parent) = atom.GetParentNode()
    {
        let _ = selection.Collapse(cx, Some(&parent), atom.index());
    }
}
