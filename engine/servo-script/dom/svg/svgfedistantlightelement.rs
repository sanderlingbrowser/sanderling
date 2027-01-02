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

use crate::dom::bindings::codegen::Bindings::SVGFEDistantLightElementBinding::SVGFEDistantLightElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEDistantLightElement>
#[dom_struct]
pub(crate) struct SVGFEDistantLightElement {
    svgelement: SVGElement,
    azimuth: MutNullableDom<SVGAnimatedNumber>,
    elevation: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGFEDistantLightElement {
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
            azimuth: Default::default(),
            elevation: Default::default(),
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

impl SVGFEDistantLightElementMethods<crate::DomTypeHolder> for SVGFEDistantLightElement {
    svg_number_attributes! {
        Azimuth => azimuth, "azimuth", 0.;
        Elevation => elevation, "elevation", 0.;
    }
}

impl VirtualMethods for SVGFEDistantLightElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
