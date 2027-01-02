/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGRadialGradientElementBinding::SVGRadialGradientElementMethods;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svggradientelement::SVGGradientElement;

#[dom_struct]
pub(crate) struct SVGRadialGradientElement {
    svggradientelement: SVGGradientElement,
    cx: MutNullableDom<SVGAnimatedLength>,
    cy: MutNullableDom<SVGAnimatedLength>,
    r: MutNullableDom<SVGAnimatedLength>,
    fx: MutNullableDom<SVGAnimatedLength>,
    fy: MutNullableDom<SVGAnimatedLength>,
    fr: MutNullableDom<SVGAnimatedLength>,
}

impl SVGRadialGradientElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGRadialGradientElement {
        SVGRadialGradientElement {
            svggradientelement: SVGGradientElement::new_inherited(local_name, prefix, document),
            cx: Default::default(),
            cy: Default::default(),
            r: Default::default(),
            fx: Default::default(),
            fy: Default::default(),
            fr: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGRadialGradientElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGRadialGradientElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGRadialGradientElementMethods<crate::DomTypeHolder> for SVGRadialGradientElement {
    svg_length_attributes! {
        Cx => cx, Horizontal, "50%";
        Cy => cy, Vertical, "50%";
        R => r, Other, "50%";
        Fx => fx, Horizontal, "50%";
        Fy => fy, Vertical, "50%";
        Fr => fr, Other, "0%";
    }
}

impl VirtualMethods for SVGRadialGradientElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGradientElement>() as &dyn VirtualMethods)
    }
}
