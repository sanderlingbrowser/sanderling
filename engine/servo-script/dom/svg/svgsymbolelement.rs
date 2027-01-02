/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGSymbolElementBinding::SVGSymbolElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGSymbolElement {
    svggraphicselement: SVGGraphicsElement,
    view_box: MutNullableDom<SVGAnimatedRect>,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
}

impl SVGSymbolElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSymbolElement {
        SVGSymbolElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            view_box: Default::default(),
            preserve_aspect_ratio: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSymbolElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGSymbolElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGSymbolElementMethods<crate::DomTypeHolder> for SVGSymbolElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGSymbolElement__viewBox>
    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        self.view_box
            .or_init(|| SVGAnimatedRect::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGSymbolElement__preserveAspectRatio>
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }
}

impl VirtualMethods for SVGSymbolElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }
}
