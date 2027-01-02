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

use crate::dom::bindings::codegen::Bindings::SVGFECompositeElementBinding::SVGFECompositeElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFECompositeElement>
#[dom_struct]
pub(crate) struct SVGFECompositeElement {
    svgelement: SVGElement,
    in1: MutNullableDom<SVGAnimatedString>,
    in2: MutNullableDom<SVGAnimatedString>,
    operator: MutNullableDom<SVGAnimatedEnumeration>,
    k1: MutNullableDom<SVGAnimatedNumber>,
    k2: MutNullableDom<SVGAnimatedNumber>,
    k3: MutNullableDom<SVGAnimatedNumber>,
    k4: MutNullableDom<SVGAnimatedNumber>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
}

impl SVGFECompositeElement {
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
            in2: Default::default(),
            operator: Default::default(),
            k1: Default::default(),
            k2: Default::default(),
            k3: Default::default(),
            k4: Default::default(),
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

impl SVGFECompositeElementMethods<crate::DomTypeHolder> for SVGFECompositeElement {
    svg_string_attributes! {
        In1 => in1, "in";
        In2 => in2, "in2";
        Result => result, "result";
    }

    svg_enumeration_attributes! {
        Operator => operator, "operator", COMPOSITE_OPERATORS, 1;
    }

    svg_number_attributes! {
        K1 => k1, "k1", 0.;
        K2 => k2, "k2", 0.;
        K3 => k3, "k3", 0.;
        K4 => k4, "k4", 0.;
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }
}

impl VirtualMethods for SVGFECompositeElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
