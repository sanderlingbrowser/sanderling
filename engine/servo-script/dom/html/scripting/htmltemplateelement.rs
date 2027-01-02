/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::Element;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{Node, NodeTraits};

#[dom_struct]
pub(crate) struct HTMLTemplateElement {
    htmlelement: HTMLElement,

    /// <https://html.spec.whatwg.org/multipage/#template-contents>
    contents: MutNullableDom<DocumentFragment>,
}

impl HTMLTemplateElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLTemplateElement {
        HTMLTemplateElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            contents: MutNullableDom::new(None),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#template-adopting-steps>
    ///
    /// Changed for Sanderling: returns the contents and the document that they go to, as `Node::adopt`
    /// takes care of them. They can have templates too, and so on.
    pub(crate) fn contents_to_adopt(
        &self,
        cx: &mut JSContext,
    ) -> (DomRoot<DocumentFragment>, DomRoot<Document>) {
        // Step 1.
        let doc = self
            .owner_document()
            .appropriate_template_contents_owner_document(cx);
        // Step 2.
        (self.Content(cx), doc)
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLTemplateElement> {
        let n = Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLTemplateElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        );

        n.upcast::<Node>().set_weird_parser_insertion_mode();
        n
    }

    pub(crate) fn set_contents(&self, document_fragment: Option<&DocumentFragment>) {
        self.contents.set(document_fragment);
    }
}

impl HTMLTemplateElementMethods<crate::DomTypeHolder> for HTMLTemplateElement {
    // Sanderling: <https://html.spec.whatwg.org/multipage/#dom-template-htmlfor>
    make_getter!(HtmlFor, "for");
    make_setter!(SetHtmlFor, "for");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootmode
    make_enumerated_getter!(
        ShadowRootMode,
        "shadowrootmode",
        "open" | "closed",
        missing => "",
        invalid => ""
    );

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootmode
    make_atomic_setter!(SetShadowRootMode, "shadowrootmode");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootdelegatesfocus
    make_bool_getter!(ShadowRootDelegatesFocus, "shadowrootdelegatesfocus");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootdelegatesfocus
    make_bool_setter!(SetShadowRootDelegatesFocus, "shadowrootdelegatesfocus");

    // https://html.spec.whatwg.org/multipage/#attr-template-shadowrootslotassignment
    make_enumerated_getter!(
        ShadowRootSlotAssignment,
        "shadowrootslotassignment",
        "named" | "manual",
        missing => "named",
        invalid => "named"
    );

    // https://html.spec.whatwg.org/multipage/#attr-template-shadowrootslotassignment
    make_atomic_setter!(SetShadowRootSlotAssignment, "shadowrootslotassignment");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootclonable
    make_bool_getter!(ShadowRootClonable, "shadowrootclonable");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootclonable
    make_bool_setter!(SetShadowRootClonable, "shadowrootclonable");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootserializable
    make_bool_getter!(ShadowRootSerializable, "shadowrootserializable");

    // https://html.spec.whatwg.org/multipage/#dom-template-shadowrootserializable
    make_bool_setter!(SetShadowRootSerializable, "shadowrootserializable");

    /// <https://html.spec.whatwg.org/multipage/#dom-template-shadowrootcustomelementregistry>
    fn ShadowRootCustomElementRegistry(&self) -> DOMString {
        self.upcast::<Element>()
            .get_string_attribute(&LocalName::from("shadowrootcustomelementregistry"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-template-shadowrootcustomelementregistry>
    fn SetShadowRootCustomElementRegistry(&self, cx: &mut JSContext, value: DOMString) {
        self.upcast::<Element>().set_string_attribute(
            cx,
            &LocalName::from("shadowrootcustomelementregistry"),
            value,
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-template-content>
    fn Content(&self, cx: &mut js::context::JSContext) -> DomRoot<DocumentFragment> {
        self.contents.or_init(|| {
            // https://html.spec.whatwg.org/multipage/#template-contents
            // Step 1. Let document be the template element's node document's appropriate template contents owner document.
            let doc = self.owner_document();
            // Step 2. Create a DocumentFragment object whose node document is document and host is the template element.
            let document_fragment = doc
                .appropriate_template_contents_owner_document(cx)
                .CreateDocumentFragment(cx);
            document_fragment.set_host(self.upcast());
            // Step 3. Set the template element's template contents to the newly created DocumentFragment object.
            document_fragment
        })
    }
}

impl VirtualMethods for HTMLTemplateElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>() as &dyn VirtualMethods)
    }
}
