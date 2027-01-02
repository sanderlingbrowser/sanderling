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

use crate::dom::bindings::codegen::Bindings::SVGFEPointLightElementBinding::SVGFEPointLightElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatednumber::{SVGAnimatedNumber, svg_number_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEPointLightElement>
#[dom_struct]
pub(crate) struct SVGFEPointLightElement {
    svgelement: SVGElement,
    x: MutNullableDom<SVGAnimatedNumber>,
    y: MutNullableDom<SVGAnimatedNumber>,
    z: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGFEPointLightElement {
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

impl SVGFEPointLightElementMethods<crate::DomTypeHolder> for SVGFEPointLightElement {
    svg_number_attributes! {
        X => x, "x", 0.;
        Y => y, "y", 0.;
        Z => z, "z", 0.;
    }
}

impl VirtualMethods for SVGFEPointLightElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
