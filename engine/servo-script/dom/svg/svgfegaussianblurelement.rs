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

use crate::dom::bindings::codegen::Bindings::SVGFEGaussianBlurElementBinding::SVGFEGaussianBlurElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEGaussianBlurElement>
#[dom_struct]
pub(crate) struct SVGFEGaussianBlurElement {
    svgelement: SVGElement,
    in1: MutNullableDom<SVGAnimatedString>,
    std_deviation_x: MutNullableDom<SVGAnimatedNumber>,
    std_deviation_y: MutNullableDom<SVGAnimatedNumber>,
    edge_mode: MutNullableDom<SVGAnimatedEnumeration>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
}

impl SVGFEGaussianBlurElement {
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
            std_deviation_x: Default::default(),
            std_deviation_y: Default::default(),
            edge_mode: Default::default(),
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

impl SVGFEGaussianBlurElementMethods<crate::DomTypeHolder> for SVGFEGaussianBlurElement {
    svg_string_attributes! {
        In1 => in1, "in";
        Result => result, "result";
    }

    svg_number_attributes! {
        StdDeviationX => std_deviation_x, "stdDeviation", 0., 0;
        StdDeviationY => std_deviation_y, "stdDeviation", 0., 1;
    }

    svg_enumeration_attributes! {
        EdgeMode => edge_mode, "edgeMode", EDGE_MODES, 3;
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }

    /// <https://drafts.csswg.org/filter-effects-1/#dom-svgfegaussianblurelement-setstddeviation>
    fn SetStdDeviation(&self, cx: &mut JSContext, x: Finite<f32>, y: Finite<f32>) {
        self.upcast::<Element>().set_string_attribute(
            cx,
            &LocalName::from("stdDeviation"),
            format!("{} {}", *x, *y).into(),
        );
    }
}

impl VirtualMethods for SVGFEGaussianBlurElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
