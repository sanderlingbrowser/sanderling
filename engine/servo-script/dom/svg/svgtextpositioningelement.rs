/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;

use crate::dom::bindings::codegen::Bindings::SVGTextPositioningElementBinding::SVGTextPositioningElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlengthlist::SVGAnimatedLengthList;
use crate::dom::svg::svganimatednumberlist::SVGAnimatedNumberList;
use crate::dom::svg::svglength::SVGLengthDirection;
use crate::dom::svg::svgtextcontentelement::SVGTextContentElement;

#[dom_struct]
pub(crate) struct SVGTextPositioningElement {
    svgtextcontentelement: SVGTextContentElement,
    x: MutNullableDom<SVGAnimatedLengthList>,
    y: MutNullableDom<SVGAnimatedLengthList>,
    dx: MutNullableDom<SVGAnimatedLengthList>,
    dy: MutNullableDom<SVGAnimatedLengthList>,
    rotate: MutNullableDom<SVGAnimatedNumberList>,
}

impl SVGTextPositioningElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGTextPositioningElement {
        SVGTextPositioningElement {
            svgtextcontentelement: SVGTextContentElement::new_inherited(tag_name, prefix, document),
            x: Default::default(),
            y: Default::default(),
            dx: Default::default(),
            dy: Default::default(),
            rotate: Default::default(),
        }
    }
}

impl SVGTextPositioningElementMethods<crate::DomTypeHolder> for SVGTextPositioningElement {
    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPositioningElement__x>
    fn X(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedLengthList> {
        self.x
            .or_init(|| SVGAnimatedLengthList::new(cx, self.upcast(), LocalName::from("x"), SVGLengthDirection::Horizontal))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPositioningElement__y>
    fn Y(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedLengthList> {
        self.y
            .or_init(|| SVGAnimatedLengthList::new(cx, self.upcast(), LocalName::from("y"), SVGLengthDirection::Vertical))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPositioningElement__dx>
    fn Dx(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedLengthList> {
        self.dx
            .or_init(|| SVGAnimatedLengthList::new(cx, self.upcast(), LocalName::from("dx"), SVGLengthDirection::Horizontal))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPositioningElement__dy>
    fn Dy(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedLengthList> {
        self.dy
            .or_init(|| SVGAnimatedLengthList::new(cx, self.upcast(), LocalName::from("dy"), SVGLengthDirection::Vertical))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextPositioningElement__rotate>
    fn Rotate(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedNumberList> {
        self.rotate
            .or_init(|| SVGAnimatedNumberList::new(cx, self.upcast(), LocalName::from("rotate")))
    }
}

impl VirtualMethods for SVGTextPositioningElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGTextContentElement>() as &dyn VirtualMethods)
    }
}
