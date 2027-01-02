/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name};
use js::context::JSContext;
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGTextPathElementBinding::SVGTextPathElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::svg::svgtextcontentelement::SVGTextContentElement;

#[dom_struct]
pub(crate) struct SVGTextPathElement {
    svgtextcontentelement: SVGTextContentElement,
    start_offset: MutNullableDom<SVGAnimatedLength>,
    method: MutNullableDom<SVGAnimatedEnumeration>,
    spacing: MutNullableDom<SVGAnimatedEnumeration>,
    side: MutNullableDom<SVGAnimatedEnumeration>,
    href: MutNullableDom<SVGAnimatedString>,
}

impl SVGTextPathElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGTextPathElement {
        SVGTextPathElement {
            svgtextcontentelement: SVGTextContentElement::new_inherited(local_name, prefix, document),
            start_offset: Default::default(),
            method: Default::default(),
            spacing: Default::default(),
            side: Default::default(),
            href: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGTextPathElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGTextPathElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGTextPathElementMethods<crate::DomTypeHolder> for SVGTextPathElement {
    svg_length_attributes! {
        StartOffset => start_offset, Other, "0", "startOffset";
    }

    svg_enumeration_attributes! {
        Method => method, "method", PATH_METHODS, 1;
        Spacing => spacing, "spacing", PATH_SPACINGS, 2;
        Side => side, "side", PATH_SIDES, 1;
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPathElement__href>
    fn Href(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.href
            .or_init(|| SVGAnimatedString::new(cx, self.upcast(), local_name!("href")))
    }
}

impl VirtualMethods for SVGTextPathElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGTextContentElement>() as &dyn VirtualMethods)
    }
}
