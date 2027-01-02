/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: Joining two blocks whose `white-space` differs, which the specification does not
//! treat. As in other browsers, only the first line of the second block moves into the first one,
//! and it keeps its `white-space`, so that no spaces or line breaks are lost.

use html5ever::local_name;
use js::context::JSContext;
use script_bindings::inheritance::Castable;
use script_bindings::str::DOMString;
use style::computed_values::text_wrap_mode::T as TextWrapMode;
use style::computed_values::white_space_collapse::T as WhiteSpaceCollapse;
use style::properties::{LonghandId, PropertyDeclarationId};
use style::rule_tree::CascadeOrigin;

use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::codegen::Bindings::CharacterDataBinding::CharacterDataMethods;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SelectionBinding::SelectionMethods;
use crate::dom::bindings::codegen::Bindings::TextBinding::TextMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::contenteditable::node::{
    RecordedValueAndCommandOfNode, move_preserving_ranges, record_the_values,
};
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::selection::Selection;
use crate::dom::text::Text;

type WhiteSpace = (WhiteSpaceCollapse, TextWrapMode);

fn white_space(cx: &mut JSContext, node: &Node) -> Option<WhiteSpace> {
    let element = match node.downcast::<Element>() {
        Some(element) => DomRoot::from_ref(element),
        None => node.GetParentElement()?,
    };
    let style = element.style(cx)?;
    let text = style.get_inherited_text();
    Some((text.white_space_collapse, text.text_wrap_mode))
}

/// The shorthand, or nothing if there is no keyword for the two.
fn keyword(white_space: WhiteSpace) -> Option<&'static str> {
    Some(match white_space {
        (WhiteSpaceCollapse::Collapse, TextWrapMode::Wrap) => "normal",
        (WhiteSpaceCollapse::Collapse, TextWrapMode::Nowrap) => "nowrap",
        (WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap) => "pre-wrap",
        (WhiteSpaceCollapse::Preserve, TextWrapMode::Nowrap) => "pre",
        (WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Wrap) => "pre-line",
        (WhiteSpaceCollapse::BreakSpaces, TextWrapMode::Wrap) => "break-spaces",
        _ => return None,
    })
}

/// Whether the page decided how white space in `node` is shown, and not only the browser's own
/// rules, such as the one for `<pre>`.
fn is_white_space_from_the_page(cx: &mut JSContext, node: &Node) -> bool {
    let document = node.owner_document();
    for ancestor in node.inclusive_ancestors(ShadowIncluding::No) {
        let Some(element) = ancestor.downcast::<Element>() else {
            continue;
        };
        let Some(style) = element.style(cx) else {
            continue;
        };
        {
            let guard = document.style_shared_author_lock().read();
            let is_set = style.rules.as_ref().is_some_and(|rules| {
                rules.self_and_ancestors().any(|rule| {
                    rule.cascade_level().origin() == CascadeOrigin::Author
                        && rule.style_source().is_some_and(|source| {
                            let declarations = source.read(&guard);
                            [LonghandId::WhiteSpaceCollapse, LonghandId::TextWrapMode]
                                .into_iter()
                                .any(|id| {
                                    declarations.contains(PropertyDeclarationId::Longhand(id))
                                })
                        })
                })
            });
            if is_set {
                return true;
            }
        }
        // If it isn't inherited, then a rule of the browser counts.
        if let Some(parent) = ancestor.GetParentElement()
            && white_space(cx, &ancestor) != white_space(cx, parent.upcast())
        {
            return false;
        }
    }
    false
}

/// The `<br>` or the preserved line feed that ends a line inside of `node`. For text, also where
/// the line feed is, in UTF-16 units.
fn first_line_break(cx: &mut JSContext, node: &Node) -> Option<(DomRoot<Node>, u32)> {
    let nodes: Vec<_> = node.traverse_preorder(ShadowIncluding::No).collect();
    for node in nodes {
        if node.is::<HTMLBRElement>() {
            return Some((node, 0));
        }
        if node.is_block_node(cx) {
            return None;
        }
        let offset = node.downcast::<Text>().and_then(|text| {
            let data = text.data();
            let position = data.find('\n')?;
            Some(data[..position].encode_utf16().count() as u32)
        });
        if let Some(offset) = offset
            && white_space(cx, &node)
                .is_some_and(|(collapse, _)| collapse != WhiteSpaceCollapse::Collapse)
        {
            return Some((node, offset));
        }
    }
    None
}

/// Splits `sibling` at its first line break and removes that line break. What was before it is then
/// a sibling before what was after it, and is returned.
fn split_at_line_break(
    cx: &mut JSContext,
    sibling: &Node,
    line_break: DomRoot<Node>,
    offset: u32,
) -> Option<DomRoot<Node>> {
    let container = sibling.GetParentNode()?;
    let mut before = None;
    let mut after = line_break;
    if offset > 0 {
        let rest = after.downcast::<Text>()?.SplitText(cx, offset).ok()?;
        before = Some(after);
        after = DomRoot::upcast(rest);
    }
    let line_break = after.clone();
    // The elements around the line break are split, as in "split the parent".
    while let Some(parent) = after.GetParentNode().filter(|parent| *parent != container) {
        let children: Vec<_> = parent
            .children()
            .take_while(|child| *child != after)
            .collect();
        before = None;
        if !children.is_empty() {
            let copy = parent.CloneNode(cx, false).ok()?;
            if let Some(element) = parent.downcast::<Element>() {
                element.remove_attribute_by_name(cx, &local_name!("id"));
            }
            parent
                .GetParentNode()?
                .InsertBefore(cx, &copy, Some(&parent))
                .ok()?;
            for child in children {
                move_preserving_ranges(cx, &child, |cx| copy.AppendChild(cx, &child));
            }
            before = Some(copy);
        }
        after = parent;
    }
    if let Some(data) = line_break.downcast::<CharacterData>() {
        let _ = data.DeleteData(cx, 0, 1);
    }
    if line_break.is_empty() || line_break.is::<HTMLBRElement>() {
        remove_with_empty_parents(cx, line_break, &container);
    }
    before
}

/// Removes `node`, and then the elements around it that are empty without it, up to `limit`.
fn remove_with_empty_parents(cx: &mut JSContext, node: DomRoot<Node>, limit: &Node) {
    let mut node = node;
    while let Some(parent) = node.GetParentNode() {
        if !node.is_editable(cx) {
            return;
        }
        node.remove_self(cx);
        if *parent == *limit || parent.children_count() > 0 {
            return;
        }
        node = parent;
    }
}

/// The siblings from `first` on that are on the same line. The line break after them is removed.
fn cut_out_line(cx: &mut JSContext, first: DomRoot<Node>) -> Vec<DomRoot<Node>> {
    let mut line = vec![];
    let mut next = Some(first);
    while let Some(sibling) = next {
        if sibling.is_block_node(cx) {
            break;
        }
        if let Some((line_break, offset)) = first_line_break(cx, &sibling) {
            line.extend(split_at_line_break(cx, &sibling, line_break, offset));
            break;
        }
        next = sibling.GetNextSibling();
        line.push(sibling);
    }
    line
}

/// Takes the place of the steps 32 to 34 of
/// <https://w3c.github.io/editing/docs/execCommand/#delete-the-selection> if white space is not
/// shown in the same way where the selection starts, in `start_node`, as in `end_block`.
/// Does nothing and returns `None` otherwise.
pub(crate) fn join_first_line(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    (start_node, offset_of_start): (&Node, u32),
    start_block: &Node,
    end_block: &Node,
) -> Option<Vec<RecordedValueAndCommandOfNode>> {
    let wanted = white_space(cx, end_block)?;
    let present = white_space(cx, start_block)?;
    let mut content_before = offset_of_start
        .checked_sub(1)
        .and_then(|index| start_node.children().nth(index as usize))
        .unwrap_or_else(|| DomRoot::from_ref(start_node));
    while let Some(last) = content_before.GetLastChild() {
        content_before = last;
    }
    if wanted == present && white_space(cx, &content_before)? == wanted {
        return None;
    }
    let mut insert_before = None;
    let first = if start_block.is_ancestor_of(end_block) {
        insert_before = Some(child_around(start_block, end_block)?);
        end_block.GetFirstChild()?
    } else if end_block.is_ancestor_of(start_block) {
        child_around(end_block, start_block)?.GetNextSibling()?
    } else {
        end_block.GetFirstChild()?
    };
    if first.is_block_node(cx) {
        return None;
    }
    let is_from_the_page = wanted != present
        && (is_white_space_from_the_page(cx, start_block)
            || is_white_space_from_the_page(cx, end_block));

    let offset = match insert_before {
        Some(ref child) => child.index(),
        None => start_block.len(),
    };
    let _ = selection.Collapse(cx, Some(start_block), offset);
    let last = match insert_before {
        Some(ref child) => child.GetPreviousSibling(),
        None => start_block.GetLastChild(),
    };
    if let Some(last) = last
        && last.is::<HTMLBRElement>()
        && last.is_editable(cx)
    {
        last.remove_self(cx);
    }

    let line = cut_out_line(cx, first);
    let values = record_the_values(cx, line.clone());
    // What has its own white space keeps it anyway.
    let is_from_the_page = is_from_the_page &&
        line.iter()
            .any(|node| !node.is::<Element>() || white_space(cx, node) == Some(wanted));
    for node in &line {
        move_preserving_ranges(cx, node, |cx| {
            start_block.InsertBefore(cx, node, insert_before.as_deref())
        });
    }
    if let Some(first) = line.first()
        && is_from_the_page
        && let Some(keyword) = keyword(wanted)
    {
        let span = if line.len() == 1 && first.is::<HTMLElement>() && !first.is_atom(cx) {
            first.clone()
        } else {
            let span = DomRoot::upcast::<Node>(document.create_element(cx, "span"));
            let _ = start_block.InsertBefore(cx, &span, Some(first));
            for node in &line {
                move_preserving_ranges(cx, node, |cx| span.AppendChild(cx, node));
            }
            span
        };
        if let Some(element) = span.downcast::<HTMLElement>() {
            let _ = element.Style(cx).SetProperty(
                cx,
                DOMString::from("white-space"),
                DOMString::from(keyword),
                DOMString::new(),
            );
        }
    }

    // The second block goes if nothing is left in it.
    let after = insert_before
        .as_ref()
        .and_then(|child| child.GetNextSibling());
    let mut block = DomRoot::from_ref(end_block);
    while block.children_count() == 0 && !block.is_inclusive_ancestor_of(start_block) {
        let Some(parent) = block.GetParentNode() else {
            break;
        };
        if !block.is_editable(cx) {
            break;
        }
        block.remove_self(cx);
        block = parent;
    }
    // It also ended the line.
    if let Some(after) = after
        && insert_before.is_some_and(|child| !child.has_parent())
        && after.is_inline_node(cx)
        && !after.is::<HTMLBRElement>()
    {
        let br = document.create_element(cx, "br");
        let _ = start_block.InsertBefore(cx, br.upcast(), Some(&after));
    }
    Some(values)
}

/// The child of `outer` that `inner` is in.
fn child_around(outer: &Node, inner: &Node) -> Option<DomRoot<Node>> {
    inner
        .inclusive_ancestors(ShadowIncluding::No)
        .find(|ancestor| ancestor.GetParentNode().is_some_and(|parent| *parent == *outer))
}

/// Deleting from the start of a line in `start_block` into the first line of a block inside of it
/// takes away whole lines, so there is nothing to join. As in other browsers, the inner block stays
/// a block. Returns what is deleted then: the index of the first child of `start_block`. This has to
/// be asked before anything is deleted.
pub(crate) fn lines_before_block(
    cx: &mut JSContext,
    (start_node, start_offset): (&Node, u32),
    start_block: &Node,
    end_block: &Node,
) -> Option<u32> {
    if !start_block.is_ancestor_of(end_block) ||
        end_block.GetFirstChild()?.is_block_node(cx) ||
        !start_node.is_place_at_line_start(cx, start_offset, start_block)
    {
        return None;
    }
    let first = if *start_node == *start_block {
        start_offset
    } else {
        child_around(start_block, start_node)?.index()
    };
    // What is before the start in the same child isn't selected.
    let mut keeps_first = false;
    if *start_node != *start_block {
        keeps_first = start_offset > 0 ||
            start_node
                .inclusive_ancestors(ShadowIncluding::No)
                .take_while(|ancestor| {
                    ancestor
                        .GetParentNode()
                        .is_some_and(|parent| *parent != *start_block)
                })
                .any(|ancestor| ancestor.GetPreviousSibling().is_some());
    }
    // Right before the block there is no line, if nothing is between the two.
    let last = child_around(start_block, end_block)?.index();
    let between: Vec<_> = start_block
        .children()
        .take(last as usize)
        .skip(first as usize)
        .collect();
    between
        .iter()
        .any(|child| child.ends_a_line(cx).is_some())
        .then_some(if keeps_first { first + 1 } else { first })
}

/// Removes what is left of the lines that [`lines_before_block`] found.
pub(crate) fn delete_lines_before_block(
    cx: &mut JSContext,
    selection: &Selection,
    first: u32,
    start_block: &Node,
    end_block: &Node,
) {
    if let Some(reference) = child_around(start_block, end_block) {
        let rest: Vec<_> = start_block
            .children()
            .take(reference.index() as usize)
            .skip(first as usize)
            .collect();
        for child in rest {
            if child.is_editable(cx) {
                child.remove_self(cx);
            }
        }
    }
    let _ = selection.Collapse(cx, Some(end_block), 0);
}
