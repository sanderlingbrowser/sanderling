/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedNumberListBinding::SVGAnimatedNumberListMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgnumberlist::SVGNumberList;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedNumberList>
#[dom_struct]
pub(crate) struct SVGAnimatedNumberList {
    reflector_: Reflector,
    base: Dom<SVGNumberList>,
    /// The same object in SVG 2, but not in other browsers.
    animated: Dom<SVGNumberList>,
}

impl SVGAnimatedNumberList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
    ) -> DomRoot<SVGAnimatedNumberList> {
        let base = SVGNumberList::new(cx, element, name.clone(), false);
        let animated = SVGNumberList::new(cx, element, name, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedNumberList {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedNumberListMethods<crate::DomTypeHolder> for SVGAnimatedNumberList {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedNumberList__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGNumberList> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedNumberList__animVal>
    fn AnimVal(&self) -> DomRoot<SVGNumberList> {
        DomRoot::from_ref(&self.animated)
    }
}
