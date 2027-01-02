/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGComponentTransferFunctionElementBinding::SVGComponentTransferFunctionElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svganimatednumberlist::SVGAnimatedNumberList;
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGComponentTransferFunctionElement>
#[dom_struct]
pub(crate) struct SVGComponentTransferFunctionElement {
    svgelement: SVGElement,
    type_: MutNullableDom<SVGAnimatedEnumeration>,
    table_values: MutNullableDom<SVGAnimatedNumberList>,
    slope: MutNullableDom<SVGAnimatedNumber>,
    intercept: MutNullableDom<SVGAnimatedNumber>,
    amplitude: MutNullableDom<SVGAnimatedNumber>,
    exponent: MutNullableDom<SVGAnimatedNumber>,
    offset: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGComponentTransferFunctionElement {
    pub(crate) fn new_inherited(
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
            type_: Default::default(),
            table_values: Default::default(),
            slope: Default::default(),
            intercept: Default::default(),
            amplitude: Default::default(),
            exponent: Default::default(),
            offset: Default::default(),
        }
    }
}

impl SVGComponentTransferFunctionElementMethods<crate::DomTypeHolder> for SVGComponentTransferFunctionElement {
    svg_enumeration_attributes! {
        Type => type_, "type", TRANSFER_TYPES, 1;
    }

    fn TableValues(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedNumberList> {
        self.table_values.or_init(|| {
            SVGAnimatedNumberList::new(cx, self.upcast(), LocalName::from("tableValues"))
        })
    }

    svg_number_attributes! {
        Slope => slope, "slope", 1.;
        Intercept => intercept, "intercept", 0.;
        Amplitude => amplitude, "amplitude", 1.;
        Exponent => exponent, "exponent", 1.;
        Offset => offset, "offset", 0.;
    }
}

impl VirtualMethods for SVGComponentTransferFunctionElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
