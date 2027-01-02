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

use crate::dom::bindings::codegen::Bindings::SVGFESpecularLightingElementBinding::SVGFESpecularLightingElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFESpecularLightingElement>
#[dom_struct]
pub(crate) struct SVGFESpecularLightingElement {
    svgelement: SVGElement,
    in1: MutNullableDom<SVGAnimatedString>,
    surface_scale: MutNullableDom<SVGAnimatedNumber>,
    specular_constant: MutNullableDom<SVGAnimatedNumber>,
    specular_exponent: MutNullableDom<SVGAnimatedNumber>,
    kernel_unit_length_x: MutNullableDom<SVGAnimatedNumber>,
    kernel_unit_length_y: MutNullableDom<SVGAnimatedNumber>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
}

impl SVGFESpecularLightingElement {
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
            in1: Default::default(),
            surface_scale: Default::default(),
            specular_constant: Default::default(),
            specular_exponent: Default::default(),
            kernel_unit_length_x: Default::default(),
            kernel_unit_length_y: Default::default(),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            result: Default::default(),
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

impl SVGFESpecularLightingElementMethods<crate::DomTypeHolder> for SVGFESpecularLightingElement {
    svg_string_attributes! {
        In1 => in1, "in";
        Result => result, "result";
    }

    svg_number_attributes! {
        SurfaceScale => surface_scale, "surfaceScale", 1.;
        SpecularConstant => specular_constant, "specularConstant", 1.;
        SpecularExponent => specular_exponent, "specularExponent", 1.;
        KernelUnitLengthX => kernel_unit_length_x, "kernelUnitLength", 0., 0;
        KernelUnitLengthY => kernel_unit_length_y, "kernelUnitLength", 0., 1;
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }
}

impl VirtualMethods for SVGFESpecularLightingElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
