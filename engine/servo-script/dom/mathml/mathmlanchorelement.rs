/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: links in formulas.

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use net_traits::blob_url_store::UrlWithBlobClaim;
use script_bindings::cell::DomRefCell;
use style::attr::AttrValue;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MathMLAnchorElementBinding::MathMLAnchorElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::document::{Document, visited};
use crate::dom::domtokenlist::DOMTokenList;
use crate::dom::element::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element, reflect_referrer_policy_attribute};
use crate::dom::links::htmlhyperlinkelementutils::{HyperlinkElement, HyperlinkElementTraits};
use crate::dom::links::relations::LinkRelations;
use crate::dom::mathmlelement::MathMLElement;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;

/// <https://w3c.github.io/mathml-core/#dom-mathmlanchorelement>
#[dom_struct]
pub(crate) struct MathMLAnchorElement {
    mathml_element: MathMLElement,
    rel_list: MutNullableDom<DOMTokenList>,
    #[no_trace]
    relations: Cell<LinkRelations>,
    #[no_trace]
    url: DomRefCell<Option<UrlWithBlobClaim>>,
}

impl MathMLAnchorElement {
    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<MathMLAnchorElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(MathMLAnchorElement {
                mathml_element: MathMLElement::new_inherited(local_name, prefix, document),
                rel_list: Default::default(),
                relations: Cell::new(LinkRelations::empty()),
                url: Default::default(),
            }),
            document,
            proto,
        )
    }
}

impl MathMLAnchorElementMethods<crate::DomTypeHolder> for MathMLAnchorElement {
    // https://w3c.github.io/mathml-core/#dom-mathmlanchorelement-target
    make_getter!(Target, "target");

    // https://w3c.github.io/mathml-core/#dom-mathmlanchorelement-target
    make_setter!(SetTarget, "target");

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-href>
    fn Href(&self, no_gc: &NoGC) -> USVString {
        self.get_href(no_gc)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-href>
    fn SetHref(&self, cx: &mut JSContext, value: USVString) {
        self.upcast::<Element>().set_string_attribute(
            cx,
            &local_name!("href"),
            DOMString::from(value.0),
        );
    }

    link_outside_html_methods!();
}

impl VirtualMethods for MathMLAnchorElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<MathMLElement>() as &dyn VirtualMethods)
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match name {
            &local_name!("rel") => AttrValue::from_serialized_tokenlist(value.into()),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn attribute_mutated(
        &self,
        cx: &mut JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        self.attribute_mutated_for_hyperlinks(cx.no_gc(), attr, mutation);

        match *attr.local_name() {
            local_name!("href") => {
                visited::address_changed(cx.no_gc(), self.upcast(), !mutation.is_removal());
            },
            local_name!("rel") | local_name!("rev") => {
                self.relations
                    .set(LinkRelations::for_element(self.upcast()));
            },
            _ => {},
        }
    }
}

impl HyperlinkElement for MathMLAnchorElement {
    fn get_url(&self) -> &DomRefCell<Option<UrlWithBlobClaim>> {
        &self.url
    }

    fn relations(&self) -> LinkRelations {
        self.relations.get()
    }
}
