/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedPreserveAspectRatioBinding::SVGAnimatedPreserveAspectRatioMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgpreserveaspectratio::SVGPreserveAspectRatio;

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGAnimatedPreserveAspectRatio>
#[dom_struct]
pub(crate) struct SVGAnimatedPreserveAspectRatio {
    reflector_: Reflector,
    base: Dom<SVGPreserveAspectRatio>,
    /// The same object in SVG 2, but not in other browsers.
    animated: Dom<SVGPreserveAspectRatio>,
}

impl SVGAnimatedPreserveAspectRatio {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
    ) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        let base = SVGPreserveAspectRatio::new(cx, element, false);
        let animated = SVGPreserveAspectRatio::new(cx, element, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedPreserveAspectRatio {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedPreserveAspectRatioMethods<crate::DomTypeHolder> for SVGAnimatedPreserveAspectRatio {
    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGAnimatedPreserveAspectRatio__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGPreserveAspectRatio> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGAnimatedPreserveAspectRatio__animVal>
    fn AnimVal(&self) -> DomRoot<SVGPreserveAspectRatio> {
        DomRoot::from_ref(&self.animated)
    }
}
