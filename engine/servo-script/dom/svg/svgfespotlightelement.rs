/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGFESpotLightElementBinding::SVGFESpotLightElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFESpotLightElement>
#[dom_struct]
pub(crate) struct SVGFESpotLightElement {
    svgelement: SVGElement,
    x: MutNullableDom<SVGAnimatedNumber>,
    y: MutNullableDom<SVGAnimatedNumber>,
    z: MutNullableDom<SVGAnimatedNumber>,
    points_at_x: MutNullableDom<SVGAnimatedNumber>,
    points_at_y: MutNullableDom<SVGAnimatedNumber>,
    points_at_z: MutNullableDom<SVGAnimatedNumber>,
    specular_exponent: MutNullableDom<SVGAnimatedNumber>,
    limiting_cone_angle: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGFESpotLightElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> Self {
        Self {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            x: Default::default(),
            y: Default::default(),
            z: Default::default(),
            points_at_x: Default::default(),
            points_at_y: Default::default(),
            points_at_z: Default::default(),
            specular_exponent: Default::default(),
            limiting_cone_angle: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(Self::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGFESpotLightElementMethods<crate::DomTypeHolder> for SVGFESpotLightElement {
    svg_number_attributes! {
        X => x, "x", 0.;
        Y => y, "y", 0.;
        Z => z, "z", 0.;
        PointsAtX => points_at_x, "pointsAtX", 0.;
        PointsAtY => points_at_y, "pointsAtY", 0.;
        PointsAtZ => points_at_z, "pointsAtZ", 0.;
        SpecularExponent => specular_exponent, "specularExponent", 1.;
        LimitingConeAngle => limiting_cone_angle, "limitingConeAngle", 0.;
    }
}

impl VirtualMethods for SVGFESpotLightElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
