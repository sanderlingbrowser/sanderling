/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGPolylineElementBinding::SVGPolylineElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svggeometryelement::SVGGeometryElement;
use crate::dom::svg::svgpointlist::SVGPointList;

#[dom_struct]
pub(crate) struct SVGPolylineElement {
    svggeometryelement: SVGGeometryElement,
    points: MutNullableDom<SVGPointList>,
    animated_points: MutNullableDom<SVGPointList>,
}

impl SVGPolylineElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGPolylineElement {
        SVGPolylineElement {
            svggeometryelement: SVGGeometryElement::new_inherited(local_name, prefix, document),
            points: Default::default(),
            animated_points: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGPolylineElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGPolylineElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGPolylineElementMethods<crate::DomTypeHolder> for SVGPolylineElement {
    /// <https://svgwg.org/svg2-draft/shapes.html#__svg__SVGAnimatedPoints__points>
    fn Points(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGPointList> {
        self.points
            .or_init(|| SVGPointList::new(cx, self.upcast(), false))
    }

    /// <https://svgwg.org/svg2-draft/shapes.html#__svg__SVGAnimatedPoints__animatedPoints>
    fn AnimatedPoints(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGPointList> {
        self.animated_points
            .or_init(|| SVGPointList::new(cx, self.upcast(), true))
    }
}

impl VirtualMethods for SVGPolylineElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGeometryElement>() as &dyn VirtualMethods)
    }
}
