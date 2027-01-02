/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, local_name, ns};
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGAnimatedStringBinding::SVGAnimatedStringMethods;
use crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedString>
///
/// This only knows which attribute it stands for, and reads and writes that.
#[dom_struct]
pub(crate) struct SVGAnimatedString {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
}

impl SVGAnimatedString {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
    ) -> DomRoot<SVGAnimatedString> {
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedString {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
            }),
            &*element.owner_window(),
        )
    }

    /// The value of the older `xlink:href`, if this stands for `href` and only that is there.
    /// <https://svgwg.org/svg2-draft/linking.html#XLinkRefAttrs>
    fn older_value(&self) -> Option<String> {
        let element = self.element.upcast::<Element>();
        if self.name != local_name!("href") || element.has_attribute(&self.name) {
            return None;
        }
        element.get_attribute_string_value_with_namespace(&ns!(xlink), &self.name)
    }
}

impl SVGAnimatedStringMethods<crate::DomTypeHolder> for SVGAnimatedString {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedString__baseVal>
    fn BaseVal(&self) -> DOMString {
        match self.older_value() {
            Some(value) => value.into(),
            None => self
                .element
                .upcast::<Element>()
                .get_string_attribute(&self.name),
        }
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedString__baseVal>
    fn SetBaseVal(&self, cx: &mut JSContext, value: DOMString) {
        let element = self.element.upcast::<Element>();
        if self.older_value().is_some() {
            let name = DOMString::from("xlink:href");
            let namespace = Some(DOMString::from(&*ns!(xlink)));
            // The name is a valid one, so this cannot fail.
            let _ = element.SetAttributeNS(
                cx,
                namespace,
                name,
                TrustedTypeOrString::String(value),
            );
        } else if self.name == local_name!("class") {
            element.set_tokenlist_attribute(cx, &self.name, value);
        } else {
            element.set_string_attribute(cx, &self.name, value);
        }
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedString__animVal>
    fn AnimVal(&self) -> DOMString {
        self.BaseVal()
    }
}

/// Defines the getters for the attributes of an SVG element that are text.
macro_rules! svg_string_attributes {
    ($($getter:ident => $field:ident, $name:literal;)*) => {
        $(
            fn $getter(
                &self,
                cx: &mut js::context::JSContext,
            ) -> DomRoot<crate::dom::svg::svganimatedstring::SVGAnimatedString> {
                self.$field.or_init(|| {
                    crate::dom::svg::svganimatedstring::SVGAnimatedString::new(
                        cx,
                        self.upcast(),
                        html5ever::LocalName::from($name),
                    )
                })
            }
        )*
    };
}

pub(crate) use svg_string_attributes;
