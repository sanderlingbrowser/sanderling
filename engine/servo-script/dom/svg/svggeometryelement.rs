/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::DOMPointBinding::DOMPointInit;
use crate::dom::bindings::codegen::Bindings::SVGGeometryElementBinding::SVGGeometryElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::geometry::dompoint::DOMPoint;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::geometry;
use crate::dom::svg::svganimatednumber::SVGAnimatedNumber;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGGeometryElement {
    svggraphicselement: SVGGraphicsElement,
    path_length: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGGeometryElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGeometryElement {
        SVGGeometryElement::new_inherited_with_state(
            ElementState::empty(),
            tag_name,
            prefix,
            document,
        )
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGeometryElement {
        SVGGeometryElement {
            svggraphicselement: SVGGraphicsElement::new_inherited_with_state(
                state, tag_name, prefix, document,
            ),
            path_length: Default::default(),
        }
    }
}

impl SVGGeometryElementMethods<crate::DomTypeHolder> for SVGGeometryElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__pathLength>
    fn PathLength(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedNumber> {
        self.path_length
            .or_init(|| SVGAnimatedNumber::new(cx, self.upcast(), LocalName::from("pathLength")))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__isPointInFill>
    fn IsPointInFill(&self, cx: &mut JSContext, point: &DOMPointInit) -> bool {
        geometry::is_point_in_fill(cx, self.upcast(), point.x, point.y)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__isPointInStroke>
    fn IsPointInStroke(&self, cx: &mut JSContext, point: &DOMPointInit) -> bool {
        geometry::is_point_in_stroke(cx, self.upcast(), point.x, point.y)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__getTotalLength>
    fn GetTotalLength(&self, cx: &mut JSContext) -> Finite<f32> {
        let outline = geometry::outline_of(cx, self.upcast());
        Finite::new(geometry::length(&outline) as f32).unwrap_or_default()
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGeometryElement__getPointAtLength>
    fn GetPointAtLength(&self, cx: &mut JSContext, distance: Finite<f32>) -> DomRoot<DOMPoint> {
        let outline = geometry::outline_of(cx, self.upcast());
        let point = geometry::point_at_length(&outline, *distance as f64);
        DOMPoint::new(cx, &self.global(), point.x, point.y, 0., 1.)
    }
}

impl VirtualMethods for SVGGeometryElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }
}
