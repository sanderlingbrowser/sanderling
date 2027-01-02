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

use crate::dom::bindings::codegen::Bindings::SVGFEConvolveMatrixElementBinding::SVGFEConvolveMatrixElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedboolean::SVGAnimatedBoolean;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedinteger::{SVGAnimatedInteger, svg_integer_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatednumberlist::SVGAnimatedNumberList;
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEConvolveMatrixElement>
#[dom_struct]
pub(crate) struct SVGFEConvolveMatrixElement {
    svgelement: SVGElement,
    in1: MutNullableDom<SVGAnimatedString>,
    order_x: MutNullableDom<SVGAnimatedInteger>,
    order_y: MutNullableDom<SVGAnimatedInteger>,
    kernel_matrix: MutNullableDom<SVGAnimatedNumberList>,
    divisor: MutNullableDom<SVGAnimatedNumber>,
    bias: MutNullableDom<SVGAnimatedNumber>,
    target_x: MutNullableDom<SVGAnimatedInteger>,
    target_y: MutNullableDom<SVGAnimatedInteger>,
    edge_mode: MutNullableDom<SVGAnimatedEnumeration>,
    kernel_unit_length_x: MutNullableDom<SVGAnimatedNumber>,
    kernel_unit_length_y: MutNullableDom<SVGAnimatedNumber>,
    preserve_alpha: MutNullableDom<SVGAnimatedBoolean>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
}

impl SVGFEConvolveMatrixElement {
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
            order_x: Default::default(),
            order_y: Default::default(),
            kernel_matrix: Default::default(),
            divisor: Default::default(),
            bias: Default::default(),
            target_x: Default::default(),
            target_y: Default::default(),
            edge_mode: Default::default(),
            kernel_unit_length_x: Default::default(),
            kernel_unit_length_y: Default::default(),
            preserve_alpha: Default::default(),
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

impl SVGFEConvolveMatrixElementMethods<crate::DomTypeHolder> for SVGFEConvolveMatrixElement {
    svg_string_attributes! {
        In1 => in1, "in";
        Result => result, "result";
    }

    svg_integer_attributes! {
        OrderX => order_x, "order", 3, 0;
        OrderY => order_y, "order", 3, 1;
        TargetX => target_x, "targetX", 0;
        TargetY => target_y, "targetY", 0;
    }

    fn KernelMatrix(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedNumberList> {
        self.kernel_matrix.or_init(|| {
            SVGAnimatedNumberList::new(cx, self.upcast(), LocalName::from("kernelMatrix"))
        })
    }

    svg_number_attributes! {
        Divisor => divisor, "divisor", 0.;
        Bias => bias, "bias", 0.;
        KernelUnitLengthX => kernel_unit_length_x, "kernelUnitLength", 0., 0;
        KernelUnitLengthY => kernel_unit_length_y, "kernelUnitLength", 0., 1;
    }

    svg_enumeration_attributes! {
        EdgeMode => edge_mode, "edgeMode", EDGE_MODES, 1;
    }

    fn PreserveAlpha(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedBoolean> {
        self.preserve_alpha
            .or_init(|| SVGAnimatedBoolean::new(cx, self.upcast(), LocalName::from("preserveAlpha")))
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }
}

impl VirtualMethods for SVGFEConvolveMatrixElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
