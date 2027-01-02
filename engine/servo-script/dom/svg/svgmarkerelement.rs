/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGAngleBinding::SVGAngleMethods;
use crate::dom::bindings::codegen::Bindings::SVGMarkerElementBinding::SVGMarkerElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svganimatedangle::SVGAnimatedAngle;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGMarkerElement {
    svgelement: SVGElement,
    ref_x: MutNullableDom<SVGAnimatedLength>,
    ref_y: MutNullableDom<SVGAnimatedLength>,
    marker_width: MutNullableDom<SVGAnimatedLength>,
    marker_height: MutNullableDom<SVGAnimatedLength>,
    marker_units: MutNullableDom<SVGAnimatedEnumeration>,
    orient_type: MutNullableDom<SVGAnimatedEnumeration>,
    orient_angle: MutNullableDom<SVGAnimatedAngle>,
    view_box: MutNullableDom<SVGAnimatedRect>,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
}

impl SVGMarkerElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGMarkerElement {
        SVGMarkerElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            ref_x: Default::default(),
            ref_y: Default::default(),
            marker_width: Default::default(),
            marker_height: Default::default(),
            marker_units: Default::default(),
            orient_type: Default::default(),
            orient_angle: Default::default(),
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
    ) -> DomRoot<SVGMarkerElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGMarkerElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGMarkerElementMethods<crate::DomTypeHolder> for SVGMarkerElement {
    svg_length_attributes! {
        RefX => ref_x, Horizontal, "0", "refX";
        RefY => ref_y, Vertical, "0", "refY";
        MarkerWidth => marker_width, Horizontal, "3", "markerWidth";
        MarkerHeight => marker_height, Vertical, "3", "markerHeight";
    }

    svg_enumeration_attributes! {
        MarkerUnits => marker_units, "markerUnits", MARKER_UNITS, 2;
        OrientType => orient_type, "orient", MARKER_ORIENTS, 2;
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__orientAngle>
    fn OrientAngle(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedAngle> {
        self.orient_angle
            .or_init(|| SVGAnimatedAngle::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__viewBox>
    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        self.view_box
            .or_init(|| SVGAnimatedRect::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__preserveAspectRatio>
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__orient>
    fn Orient(&self) -> DOMString {
        let element = self.upcast::<Element>();
        element.get_string_attribute(&LocalName::from("orient"))
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__orient>
    fn SetOrient(&self, cx: &mut JSContext, value: DOMString) {
        let element = self.upcast::<Element>();
        element.set_string_attribute(cx, &LocalName::from("orient"), value);
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__setOrientToAuto>
    fn SetOrientToAuto(&self, cx: &mut JSContext) {
        self.SetOrient(cx, "auto".into());
    }

    /// <https://svgwg.org/svg2-draft/painting.html#__svg__SVGMarkerElement__setOrientToAngle>
    fn SetOrientToAngle(&self, cx: &mut JSContext, angle: &SVGAngle) {
        self.SetOrient(cx, angle.ValueAsString());
    }
}

impl VirtualMethods for SVGMarkerElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
