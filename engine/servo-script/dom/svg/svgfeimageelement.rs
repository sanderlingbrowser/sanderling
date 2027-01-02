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

use crate::dom::bindings::codegen::Bindings::SVGFEImageElementBinding::SVGFEImageElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;
use crate::dom::svg::svganimatedstring::{SVGAnimatedString, svg_string_attributes};
use crate::dom::svg::svgelement::SVGElement;

/// <https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEImageElement>
#[dom_struct]
pub(crate) struct SVGFEImageElement {
    svgelement: SVGElement,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
    cross_origin: MutNullableDom<SVGAnimatedString>,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    result: MutNullableDom<SVGAnimatedString>,
    href: MutNullableDom<SVGAnimatedString>,
}

impl SVGFEImageElement {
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
            preserve_aspect_ratio: Default::default(),
            cross_origin: Default::default(),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            result: Default::default(),
            href: Default::default(),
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

impl SVGFEImageElementMethods<crate::DomTypeHolder> for SVGFEImageElement {
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }

    svg_string_attributes! {
        CrossOrigin => cross_origin, "crossorigin";
        Result => result, "result";
        Href => href, "href";
    }

    svg_length_attributes! {
        X => x, Horizontal, "0%";
        Y => y, Vertical, "0%";
        Width => width, Horizontal, "100%";
        Height => height, Vertical, "100%";
    }
}

impl VirtualMethods for SVGFEImageElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
