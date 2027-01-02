/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedBooleanBinding::SVGAnimatedBooleanMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedBoolean>
///
/// Added for Sanderling. This only knows which attribute it stands for, and reads and writes that.
#[dom_struct]
pub(crate) struct SVGAnimatedBoolean {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
}

impl SVGAnimatedBoolean {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
    ) -> DomRoot<SVGAnimatedBoolean> {
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedBoolean {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
            }),
            &*element.owner_window(),
        )
    }

    fn boolean(value: Option<&str>) -> bool {
        value.is_some_and(|value| value.trim_ascii() == "true")
    }
}

impl SVGAnimatedBooleanMethods<crate::DomTypeHolder> for SVGAnimatedBoolean {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedBoolean__baseVal>
    fn BaseVal(&self) -> bool {
        let element = self.element.upcast::<Element>();
        Self::boolean(element.get_attribute_string_value(&self.name).as_deref())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedBoolean__baseVal>
    fn SetBaseVal(&self, cx: &mut JSContext, value: bool) {
        let element = self.element.upcast::<Element>();
        element.set_string_attribute(cx, &self.name, value.to_string().into());
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedBoolean__animVal>
    fn AnimVal(&self) -> bool {
        let value = drawn_attribute(self.element.upcast(), &self.name);
        Self::boolean(value.as_deref())
    }
}
