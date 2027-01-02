/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGStopElementBinding::SVGStopElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatednumber::SVGAnimatedNumber;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGStopElement {
    svgelement: SVGElement,
    offset: MutNullableDom<SVGAnimatedNumber>,
}

impl SVGStopElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGStopElement {
        SVGStopElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            offset: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGStopElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGStopElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGStopElementMethods<crate::DomTypeHolder> for SVGStopElement {
    /// <https://svgwg.org/svg2-draft/pservers.html#__svg__SVGStopElement__offset>
    fn Offset(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedNumber> {
        self.offset
            .or_init(|| SVGAnimatedNumber::new(cx, self.upcast(), LocalName::from("offset")))
    }
}

impl VirtualMethods for SVGStopElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
