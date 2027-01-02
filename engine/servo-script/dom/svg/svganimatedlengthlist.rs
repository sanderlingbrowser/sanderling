/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedLengthListBinding::SVGAnimatedLengthListMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglength::SVGLengthDirection;
use crate::dom::svg::svglengthlist::SVGLengthList;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedLengthList>
#[dom_struct]
pub(crate) struct SVGAnimatedLengthList {
    reflector_: Reflector,
    base: Dom<SVGLengthList>,
    /// The same object in SVG 2, but not in other browsers.
    animated: Dom<SVGLengthList>,
}

impl SVGAnimatedLengthList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        direction: SVGLengthDirection,
    ) -> DomRoot<SVGAnimatedLengthList> {
        let base = SVGLengthList::new(cx, element, name.clone(), direction, false);
        let animated = SVGLengthList::new(cx, element, name, direction, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedLengthList {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedLengthListMethods<crate::DomTypeHolder> for SVGAnimatedLengthList {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedLengthList__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGLengthList> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedLengthList__animVal>
    fn AnimVal(&self) -> DomRoot<SVGLengthList> {
        DomRoot::from_ref(&self.animated)
    }
}
