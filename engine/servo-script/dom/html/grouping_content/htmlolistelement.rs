/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::codegen::Bindings::HTMLOListElementBinding::HTMLOListElementMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::Node;

#[dom_struct]
pub(crate) struct HTMLOListElement {
    htmlelement: HTMLElement,
}

impl HTMLOListElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLOListElement {
        HTMLOListElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLOListElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLOListElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl HTMLOListElementMethods<crate::DomTypeHolder> for HTMLOListElement {
    // https://html.spec.whatwg.org/multipage/#dom-olist-reversed
    make_bool_getter!(Reversed, "reversed");
    make_bool_setter!(SetReversed, "reversed");

    // https://html.spec.whatwg.org/multipage/#dom-olist-start
    make_int_getter!(Start, "start", 1);
    make_int_setter!(SetStart, "start");

    // https://html.spec.whatwg.org/multipage/#dom-olist-type
    make_getter!(Type, "type");
    make_setter!(SetType, "type");

    // https://html.spec.whatwg.org/multipage/#dom-olist-compact
    make_bool_getter!(Compact, "compact");
    make_bool_setter!(SetCompact, "compact");
}
