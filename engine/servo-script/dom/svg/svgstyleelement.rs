/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use net_traits::ReferrerPolicy;
use stylo_dom::ElementState;

use crate::css::stylesheet_loader::StylesheetOwner;
use crate::dom::bindings::codegen::Bindings::SVGStyleElementBinding::SVGStyleElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::styleblock::StyleBlock;
use crate::dom::css::stylesheet::StyleSheet as DOMStyleSheet;
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, ElementCreator};
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, ChildrenMutation, Node, UnbindContext};
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGStyleElement {
    svgelement: SVGElement,
    style_block: StyleBlock,
}

impl SVGStyleElement {
    pub(crate) fn style_block(&self) -> &StyleBlock {
        &self.style_block
    }

    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        creator: ElementCreator,
    ) -> SVGStyleElement {
        SVGStyleElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            style_block: StyleBlock::new(&creator),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
        creator: ElementCreator,
    ) -> DomRoot<SVGStyleElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGStyleElement::new_inherited(
                local_name, prefix, document, creator,
            )),
            document,
            proto,
        )
    }
}

impl VirtualMethods for SVGStyleElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        self.super_type().unwrap().children_changed(cx, mutation);
        self.style_block.update_unless_open(cx, self.upcast());
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        self.super_type().unwrap().bind_to_tree(cx, context);
        self.style_block.update_unless_open(cx, self.upcast());
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        self.super_type().unwrap().unbind_from_tree(cx, context);
        self.style_block.update_unless_open(cx, self.upcast());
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
        self.style_block
            .attribute_mutated(cx, self.upcast(), attr, mutation);
    }
}

impl StylesheetOwner for SVGStyleElement {
    fn increment_pending_loads_count(&self) {
        self.style_block.increment_pending_loads_count()
    }

    fn load_finished(&self, succeeded: bool) -> Option<bool> {
        self.style_block.load_finished(succeeded)
    }

    fn parser_inserted(&self) -> bool {
        self.style_block.parser_inserted()
    }

    fn potentially_render_blocking(&self) -> bool {
        self.parser_inserted()
    }

    fn referrer_policy(&self, _cx: &mut JSContext) -> ReferrerPolicy {
        ReferrerPolicy::EmptyString
    }

    fn set_origin_clean(&self, cx: &mut JSContext, origin_clean: bool) {
        if let Some(stylesheet) = self.style_block.get_cssom_stylesheet(cx, self.upcast()) {
            stylesheet.set_origin_clean(origin_clean);
        }
    }
}

impl SVGStyleElementMethods<crate::DomTypeHolder> for SVGStyleElement {
    /// <https://drafts.csswg.org/cssom/#dom-linkstyle-sheet>
    fn GetSheet(&self, cx: &mut JSContext) -> Option<DomRoot<DOMStyleSheet>> {
        self.style_block
            .get_cssom_stylesheet(cx, self.upcast())
            .map(DomRoot::upcast)
    }

    // <https://svgwg.org/svg2-draft/styling.html#StyleElementTypeAttribute>
    make_getter!(Type, "type");
    make_setter!(SetType, "type");

    // <https://svgwg.org/svg2-draft/styling.html#StyleElementMediaAttribute>
    make_getter!(Media, "media");
    make_setter!(SetMedia, "media");

    // <https://svgwg.org/svg2-draft/styling.html#StyleElementTitleAttribute>
    make_getter!(Title, "title");
    make_setter!(SetTitle, "title");
}
