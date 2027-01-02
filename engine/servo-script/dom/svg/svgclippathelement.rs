/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGClipPathElementBinding::SVGClipPathElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedtransformlist::SVGAnimatedTransformList;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGClipPathElement {
    svgelement: SVGElement,
    clip_path_units: MutNullableDom<SVGAnimatedEnumeration>,
    transform: MutNullableDom<SVGAnimatedTransformList>,
}

impl SVGClipPathElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGClipPathElement {
        SVGClipPathElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            clip_path_units: Default::default(),
            transform: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGClipPathElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGClipPathElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl SVGClipPathElementMethods<crate::DomTypeHolder> for SVGClipPathElement {
    svg_enumeration_attributes! {
        ClipPathUnits => clip_path_units, "clipPathUnits", UNIT_TYPES, 1;
    }

    /// <https://svgwg.org/svg2-draft/masking.html#__svg__SVGClipPathElement__transform>
    fn Transform(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedTransformList> {
        self.transform
            .or_init(|| SVGAnimatedTransformList::new(cx, self.upcast()))
    }
}

impl VirtualMethods for SVGClipPathElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
