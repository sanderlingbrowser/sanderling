/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name};
use js::context::JSContext;
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGPatternElementBinding::SVGPatternElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::svg::svganimatedtransformlist::SVGAnimatedTransformList;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGPatternElement {
    svgelement: SVGElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    pattern_units: MutNullableDom<SVGAnimatedEnumeration>,
    pattern_content_units: MutNullableDom<SVGAnimatedEnumeration>,
    pattern_transform: MutNullableDom<SVGAnimatedTransformList>,
    view_box: MutNullableDom<SVGAnimatedRect>,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
    href: MutNullableDom<SVGAnimatedString>,
}

impl SVGPatternElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGPatternElement {
        SVGPatternElement {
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
            pattern_units: Default::default(),
            pattern_content_units: Default::default(),
            pattern_transform: Default::default(),
            view_box: Default::default(),
            preserve_aspect_ratio: Default::default(),
            href: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGPatternElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGPatternElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl SVGPatternElementMethods<crate::DomTypeHolder> for SVGPatternElement {
    svg_length_attributes! {
        X => x, Horizontal, "0", "x";
        Y => y, Vertical, "0", "y";
        Width => width, Horizontal, "0", "width";
        Height => height, Vertical, "0", "height";
    }

    svg_enumeration_attributes! {
        PatternUnits => pattern_units, "patternUnits", UNIT_TYPES, 2;
        PatternContentUnits => pattern_content_units, "patternContentUnits", UNIT_TYPES, 1;
    }

    /// <https://svgwg.org/svg2-draft/pservers.html#__svg__SVGPatternElement__patternTransform>
    fn PatternTransform(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedTransformList> {
        self.pattern_transform
            .or_init(|| SVGAnimatedTransformList::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/pservers.html#__svg__SVGPatternElement__viewBox>
    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        self.view_box
            .or_init(|| SVGAnimatedRect::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/pservers.html#__svg__SVGPatternElement__preserveAspectRatio>
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/pservers.html#__svg__SVGPatternElement__href>
    fn Href(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.href
            .or_init(|| SVGAnimatedString::new(cx, self.upcast(), local_name!("href")))
    }
}

impl VirtualMethods for SVGPatternElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
