/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::local_name;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedRectBinding::SVGAnimatedRectMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::element::Element;
use crate::dom::geometry::domrect::DOMRect;
use crate::dom::geometry::domrectreadonly::DOMRectReadOnly;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};
use crate::dom::svg::svgsvgelement::view_box_from_attribute;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedRect>, for the attribute `viewBox`.
#[dom_struct]
pub(crate) struct SVGAnimatedRect {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    /// Writes the attribute when a script changes it.
    rect: Dom<DOMRect>,
    /// What animations make of it.
    animated: MutNullableDom<DOMRectReadOnly>,
}

impl SVGAnimatedRect {
    pub(crate) fn new(cx: &mut JSContext, element: &SVGElement) -> DomRoot<SVGAnimatedRect> {
        let window = element.owner_window();
        let rect = DOMRect::new(cx, window.upcast(), 0., 0., 0., 0.);
        rect.set_view_box_of(element);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedRect {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                rect: Dom::from_ref(&rect),
                animated: Default::default(),
            }),
            &*window,
        )
    }
}

impl SVGAnimatedRectMethods<crate::DomTypeHolder> for SVGAnimatedRect {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedRect__baseVal>
    fn GetBaseVal(&self) -> Option<DomRoot<DOMRect>> {
        let element = self.element.upcast::<Element>();
        // Chrome has a rectangle of zeros without the attribute, and pages count on one.
        let [x, y, width, height] = element
            .get_attribute_string_value(&local_name!("viewBox"))
            .and_then(|value| view_box_from_attribute(&value))
            .unwrap_or_default();
        let rect: &DOMRectReadOnly = self.rect.upcast();
        rect.set_x(x.into());
        rect.set_y(y.into());
        rect.set_width(width.into());
        rect.set_height(height.into());
        Some(DomRoot::from_ref(&self.rect))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedRect__animVal>
    fn GetAnimVal(&self, cx: &mut JSContext) -> Option<DomRoot<DOMRectReadOnly>> {
        let [x, y, width, height] = drawn_attribute(self.element.upcast(), &local_name!("viewBox"))
            .and_then(|value| view_box_from_attribute(&value))
            .unwrap_or_default()
            .map(f64::from);
        let rect = self.animated.or_init(|| {
            let window = self.element.owner_window();
            DOMRectReadOnly::new(cx, window.upcast(), None, x, y, width, height)
        });
        rect.set_x(x);
        rect.set_y(y);
        rect.set_width(width);
        rect.set_height(height);
        Some(rect)
    }
}
