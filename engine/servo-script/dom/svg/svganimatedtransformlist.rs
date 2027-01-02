/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedTransformListBinding::SVGAnimatedTransformListMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgtransformlist::SVGTransformList;

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGAnimatedTransformList>
#[dom_struct]
pub(crate) struct SVGAnimatedTransformList {
    reflector_: Reflector,
    /// Both `baseVal` and `animVal`, which are the same object since SVG 2.
    base: Dom<SVGTransformList>,
    /// The same object in SVG 2, but not in other browsers.
    animated: Dom<SVGTransformList>,
}

impl SVGAnimatedTransformList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
    ) -> DomRoot<SVGAnimatedTransformList> {
        let base = SVGTransformList::new(cx, element, false);
        let animated = SVGTransformList::new(cx, element, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedTransformList {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedTransformListMethods<crate::DomTypeHolder> for SVGAnimatedTransformList {
    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGAnimatedTransformList__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGTransformList> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGAnimatedTransformList__animVal>
    fn AnimVal(&self) -> DomRoot<SVGTransformList> {
        DomRoot::from_ref(&self.animated)
    }
}
