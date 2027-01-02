/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGLinearGradientElementBinding::SVGLinearGradientElementMethods;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svggradientelement::SVGGradientElement;

#[dom_struct]
pub(crate) struct SVGLinearGradientElement {
    svggradientelement: SVGGradientElement,
    x1: MutNullableDom<SVGAnimatedLength>,
    y1: MutNullableDom<SVGAnimatedLength>,
    x2: MutNullableDom<SVGAnimatedLength>,
    y2: MutNullableDom<SVGAnimatedLength>,
}

impl SVGLinearGradientElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGLinearGradientElement {
        SVGLinearGradientElement {
            svggradientelement: SVGGradientElement::new_inherited(local_name, prefix, document),
            x1: Default::default(),
            y1: Default::default(),
            x2: Default::default(),
            y2: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGLinearGradientElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGLinearGradientElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGLinearGradientElementMethods<crate::DomTypeHolder> for SVGLinearGradientElement {
    svg_length_attributes! {
        X1 => x1, Horizontal, "0%";
        Y1 => y1, Vertical, "0%";
        X2 => x2, Horizontal, "100%";
        Y2 => y2, Vertical, "0%";
    }
}

impl VirtualMethods for SVGLinearGradientElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGradientElement>() as &dyn VirtualMethods)
    }
}
