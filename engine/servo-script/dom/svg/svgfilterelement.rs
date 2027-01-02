/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGFilterElementBinding::SVGFilterElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGFilterElement {
    svgelement: SVGElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    filter_units: MutNullableDom<SVGAnimatedEnumeration>,
    primitive_units: MutNullableDom<SVGAnimatedEnumeration>,
}

impl SVGFilterElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGFilterElement {
        SVGFilterElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            filter_units: Default::default(),
            primitive_units: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGFilterElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGFilterElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGFilterElementMethods<crate::DomTypeHolder> for SVGFilterElement {
    svg_length_attributes! {
        X => x, Horizontal, "-10%", "x";
        Y => y, Vertical, "-10%", "y";
        Width => width, Horizontal, "120%", "width";
        Height => height, Vertical, "120%", "height";
    }

    svg_enumeration_attributes! {
        FilterUnits => filter_units, "filterUnits", UNIT_TYPES, 2;
        PrimitiveUnits => primitive_units, "primitiveUnits", UNIT_TYPES, 1;
    }
}

impl VirtualMethods for SVGFilterElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
