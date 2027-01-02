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

use crate::dom::bindings::codegen::Bindings::SVGFETurbulenceElementBinding::SVGFETurbulenceElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedinteger::{SVGAnimatedInteger, svg_integer_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFETurbulenceElement>
#[dom_struct]
pub(crate) struct SVGFETurbulenceElement {
    svgelement: SVGElement,
    base_frequency_x: MutNullableDom<SVGAnimatedNumber>,
    base_frequency_y: MutNullableDom<SVGAnimatedNumber>,
    num_octaves: MutNullableDom<SVGAnimatedInteger>,
    seed: MutNullableDom<SVGAnimatedNumber>,
    stitch_tiles: MutNullableDom<SVGAnimatedEnumeration>,
    type_: MutNullableDom<SVGAnimatedEnumeration>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
}

impl SVGFETurbulenceElement {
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
            base_frequency_x: Default::default(),
            base_frequency_y: Default::default(),
            num_octaves: Default::default(),
            seed: Default::default(),
            stitch_tiles: Default::default(),
            type_: Default::default(),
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

impl SVGFETurbulenceElementMethods<crate::DomTypeHolder> for SVGFETurbulenceElement {
    svg_number_attributes! {
        BaseFrequencyX => base_frequency_x, "baseFrequency", 0., 0;
        BaseFrequencyY => base_frequency_y, "baseFrequency", 0., 1;
        Seed => seed, "seed", 0.;
    }

    svg_integer_attributes! {
        NumOctaves => num_octaves, "numOctaves", 1;
    }

    svg_enumeration_attributes! {
        StitchTiles => stitch_tiles, "stitchTiles", STITCH_OPTIONS, 2;
        Type => type_, "type", TURBULENCE_TYPES, 2;
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }

    svg_string_attributes! {
        Result => result, "result";
    }
}

impl VirtualMethods for SVGFETurbulenceElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
