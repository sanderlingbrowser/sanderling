/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedAngleBinding::SVGAnimatedAngleMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svgelement::SVGElement;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedAngle>
#[dom_struct]
pub(crate) struct SVGAnimatedAngle {
    reflector_: Reflector,
    base: Dom<SVGAngle>,
    /// The same object in SVG 2, but not in other browsers.
    animated: Dom<SVGAngle>,
}

impl SVGAnimatedAngle {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
    ) -> DomRoot<SVGAnimatedAngle> {
        let base = SVGAngle::new(cx, element, true, false);
        let animated = SVGAngle::new(cx, element, true, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedAngle {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedAngleMethods<crate::DomTypeHolder> for SVGAnimatedAngle {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedAngle__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGAngle> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedAngle__animVal>
    fn AnimVal(&self) -> DomRoot<SVGAngle> {
        DomRoot::from_ref(&self.animated)
    }
}
