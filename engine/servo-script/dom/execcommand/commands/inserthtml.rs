/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: Servo does not have this command.

use js::context::JSContext;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::inheritance::Castable;

use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::execcommand::contenteditable::selection::SelectionDeletionStripWrappers;
use crate::dom::html::htmlbrelement::HTMLBRElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;
use crate::dom::selection::Selection;
use crate::dom::selection_range::RootedSelectionBoundary;

/// <https://w3c.github.io/editing/docs/execCommand/#the-inserthtml-command>
pub(crate) fn execute_insert_html_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    value: DOMString,
) -> bool {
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
