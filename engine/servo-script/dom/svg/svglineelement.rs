/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGLineElementBinding::SVGLineElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svggeometryelement::SVGGeometryElement;

#[dom_struct]
pub(crate) struct SVGLineElement {
    svggeometryelement: SVGGeometryElement,
    x1: MutNullableDom<SVGAnimatedLength>,
    y1: MutNullableDom<SVGAnimatedLength>,
    x2: MutNullableDom<SVGAnimatedLength>,
    y2: MutNullableDom<SVGAnimatedLength>,
}

impl SVGLineElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGLineElement {
        SVGLineElement {
            svggeometryelement: SVGGeometryElement::new_inherited(local_name, prefix, document),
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
    ) -> DomRoot<SVGLineElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGLineElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGLineElementMethods<crate::DomTypeHolder> for SVGLineElement {
    svg_length_attributes! {
        X1 => x1, Horizontal, "0";
        Y1 => y1, Vertical, "0";
        X2 => x2, Horizontal, "0";
        Y2 => y2, Vertical, "0";
    }
}

impl VirtualMethods for SVGLineElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGeometryElement>() as &dyn VirtualMethods)
    }
}
