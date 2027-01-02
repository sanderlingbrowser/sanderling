/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedLengthBinding::SVGAnimatedLengthMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglength::{SVGLength, SVGLengthDirection};

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedLength>
#[dom_struct]
pub(crate) struct SVGAnimatedLength {
    reflector_: Reflector,
    base: Dom<SVGLength>,
    /// The same object in SVG 2, but not in other browsers, and pages can ask for the value that
    /// an animation has now.
    animated: Dom<SVGLength>,
}

impl SVGAnimatedLength {
    /// An object for the attribute `name` of `element`, whose value is `default` when it is not
    /// there.
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        direction: SVGLengthDirection,
        default: &'static str,
    ) -> DomRoot<SVGAnimatedLength> {
        let base = SVGLength::new(cx, element, name.clone(), direction, default, false);
        let animated = SVGLength::new(cx, element, name, direction, default, true);
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedLength {
                reflector_: Reflector::new(),
                base: Dom::from_ref(&base),
                animated: Dom::from_ref(&animated),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGAnimatedLengthMethods<crate::DomTypeHolder> for SVGAnimatedLength {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedLength__baseVal>
    fn BaseVal(&self) -> DomRoot<SVGLength> {
        DomRoot::from_ref(&self.base)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedLength__animVal>
    fn AnimVal(&self) -> DomRoot<SVGLength> {
        DomRoot::from_ref(&self.animated)
    }
}

/// Defines the getters for the attributes of an SVG element that are lengths. Each needs a
/// field, and the name of the attribute at the end if it is not that of the field.
macro_rules! svg_length_attributes {
    ($($getter:ident => $field:ident, $direction:ident, $default:literal $(, $name:literal)?;)*) => {
        $(
            fn $getter(
                &self,
                cx: &mut js::context::JSContext,
            ) -> DomRoot<crate::dom::svg::svganimatedlength::SVGAnimatedLength> {
                self.$field.or_init(|| {
                    crate::dom::svg::svganimatedlength::SVGAnimatedLength::new(
                        cx,
                        self.upcast(),
                        html5ever::LocalName::from(
                            // The first of them counts.
                            [$($name,)? stringify!($field)][0],
                        ),
                        crate::dom::svg::svglength::SVGLengthDirection::$direction,
                        $default,
                    )
                })
            }
        )*
    };
}

pub(crate) use svg_length_attributes;
