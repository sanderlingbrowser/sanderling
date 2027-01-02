/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, Ref};
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name};
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use servo_url::ServoUrl;
use style::attr::{AttrValue, LengthOrPercentageOrAuto};

use crate::dom::bindings::codegen::Bindings::HTMLEmbedElementBinding::HTMLEmbedElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::Node_Binding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{Node, NodeDamage, NodeTraits};
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::shadowroot::ua_shadowroot::{CreateUAShadowRootForSelf, UAShadowRoot};

#[dom_struct]
pub(crate) struct HTMLEmbedElement {
    htmlelement: HTMLElement,
    /// Sanderling: has our own `<iframe>` in it while this shows a PDF file.
    shadow_tree: DomRefCell<Option<ShadowTree>>,
    content: MutNullableDom<Element>,
    has_content: Cell<bool>,
}

#[derive(Clone, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ShadowTree {
    root: Dom<ShadowRoot>,
}

impl HTMLEmbedElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLEmbedElement {
        HTMLEmbedElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            shadow_tree: Default::default(),
            content: Default::default(),
            has_content: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLEmbedElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLEmbedElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl HTMLEmbedElement {
    /// The address of the PDF file that this is for. Nothing else is shown in here.
    fn pdf_address(&self) -> Option<ServoUrl> {
        let element = self.upcast::<Element>();
        let src = element
            .get_attribute_string_value(&local_name!("src"))
            .filter(|src| !src.is_empty())?;
        let url = self.owner_document().encoding_parse_a_url(&src).ok()?;
        let mime_type = element
            .get_attribute_string_value(&local_name!("type"))
            .unwrap_or_default();
        let mime_type = mime_type.split(';').next().unwrap_or_default().trim();
        let is_pdf = if mime_type.is_empty() {
            let path = url.path().to_ascii_lowercase();
            path.ends_with(".pdf") || url.scheme() == "data" && path.starts_with("application/pdf")
        } else {
            mime_type.eq_ignore_ascii_case("application/pdf")
        };
        is_pdf.then_some(url)
    }

    fn update_content(&self, cx: &mut JSContext) {
        if let Some(content) = self.content.take() {
            content.upcast::<Node>().remove_self(cx);
        }
        let is_connected = self
            .upcast::<Node>()
            .is_connected_with_browsing_context(cx.no_gc());
        let url = is_connected.then(|| self.pdf_address()).flatten();
        self.has_content.set(url.is_some());
        if let Some(url) = url {
            let content = self.create_element_in_ua_shadowroot(cx, local_name!("iframe"));
            content.set_string_attribute(
                cx,
                &LocalName::from("-servo-object-content"),
                "".into(),
            );
            content.set_string_attribute(cx, &local_name!("src"), url.as_str().into());
            let root = self.shadow_tree(cx).root.as_rooted();
            self.content.set(Some(&content));
            let _ = root
                .upcast::<Node>()
                .AppendChild(cx, content.upcast::<Node>());
        }
        self.upcast::<Element>().dirty_presentational_hints();
        self.upcast::<Node>().dirty(cx.no_gc(), NodeDamage::Style);
    }
}

impl UAShadowRoot<ShadowTree> for HTMLEmbedElement {
    fn store_for_shadow_tree(&self, cx: &mut JSContext, shadow_root: DomRoot<ShadowRoot>) {
        let _ = self
            .shadow_tree
            .safe_borrow_mut(cx.no_gc())
            .insert(ShadowTree {
                root: shadow_root.as_traced(),
            });
    }

    fn borrow_for_shadow_tree(&self) -> Ref<'_, Option<ShadowTree>> {
        self.shadow_tree.borrow()
    }
}

impl HTMLEmbedElementMethods<crate::DomTypeHolder> for HTMLEmbedElement {
    // https://html.spec.whatwg.org/multipage/#dom-embed-src
    make_url_getter!(Src, "src");
    make_url_setter!(SetSrc, "src");

    /// <https://html.spec.whatwg.org/multipage/#dom-media-getsvgdocument>
    ///
    /// Sanderling: an `<embed>` only shows PDF files, and a page has no access to those.
    fn GetSVGDocument(&self) -> Option<DomRoot<Document>> {
        None
    }

    // https://html.spec.whatwg.org/multipage/#dom-embed-type
    make_getter!(Type, "type");
    make_setter!(SetType, "type");

    // https://html.spec.whatwg.org/multipage/#dom-embed-align
    make_getter!(Align, "align");
    make_setter!(SetAlign, "align");

    // https://html.spec.whatwg.org/multipage/#dom-embed-name
    make_getter!(Name, "name");
    make_setter!(SetName, "name");

    // <https://html.spec.whatwg.org/multipage/#dom-embed-width>
    make_getter!(Width, "width");
    // <https://html.spec.whatwg.org/multipage/#dom-embed-width>
    make_dimension_setter!(SetWidth, "width");

    // <https://html.spec.whatwg.org/multipage/#dom-embed-height>
    make_getter!(Height, "height");
    // <https://html.spec.whatwg.org/multipage/#dom-embed-height>
    make_dimension_setter!(SetHeight, "height");

    // https://html.spec.whatwg.org/multipage/#dom-embed-hspace
    make_dimension_uint_getter!(Hspace, "hspace");
    // https://html.spec.whatwg.org/multipage/#dom-embed-hspace
    make_dimension_uint_setter!(SetHspace, "hspace");

    // https://html.spec.whatwg.org/multipage/#dom-embed-vspace
    make_dimension_uint_getter!(Vspace, "vspace");
    // https://html.spec.whatwg.org/multipage/#dom-embed-vspace
    make_dimension_uint_setter!(SetVspace, "vspace");
}

impl VirtualMethods for HTMLEmbedElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>() as &dyn VirtualMethods)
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
        if matches!(*attr.local_name(), local_name!("src") | local_name!("type")) &&
            self.upcast::<Node>().is_connected()
        {
            self.update_content(cx);
        }
    }

    fn post_connection_steps(&self, cx: &mut JSContext) {
        if let Some(super_type) = self.super_type() {
            super_type.post_connection_steps(cx);
        }
        self.update_content(cx);
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") |
            local_name!("height") |
            local_name!("hspace") |
            local_name!("vspace") => AttrValue::from_dimension(value.into()),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") |
            &local_name!("height") |
            &local_name!("hspace") |
            &local_name!("vspace") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }
}

impl LayoutDom<'_, HTMLEmbedElement> {
    /// Whether the content is in a shadow tree. The element is then the box that it fills.
    pub(crate) fn shows_content(self) -> bool {
        self.unsafe_get().has_content.get()
    }

    pub(crate) fn width(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("width"))
    }

    pub(crate) fn height(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("height"))
    }

    pub(crate) fn margin_right_left(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("hspace"))
    }

    pub(crate) fn margin_top_bottom(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("vspace"))
    }
}
