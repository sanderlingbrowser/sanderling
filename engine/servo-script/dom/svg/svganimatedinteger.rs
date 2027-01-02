/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedIntegerBinding::SVGAnimatedIntegerMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svganimatednumber::parse_pair;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedInteger>
///
/// Added for Sanderling. This only knows which attribute it stands for, and reads and writes that.
#[dom_struct]
pub(crate) struct SVGAnimatedInteger {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    default: i32,
    /// Which of the two numbers of the attribute this is, if it has two.
    part: Option<usize>,
}

impl SVGAnimatedInteger {
    pub(crate) fn with_default(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        default: i32,
        part: Option<usize>,
    ) -> DomRoot<SVGAnimatedInteger> {
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedInteger {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                default,
                part,
            }),
            &*element.owner_window(),
        )
    }

    fn number(&self, value: Option<&str>) -> i32 {
        let value = value.unwrap_or_default();
        match self.part {
            Some(part) => parse_pair(value, parse_integer).map(|pair| pair[part]),
            None => parse_integer(value.trim_ascii()),
        }
        .unwrap_or(self.default)
    }
}

fn parse_integer(text: &str) -> Option<i32> {
    text.parse().ok()
}

impl SVGAnimatedIntegerMethods<crate::DomTypeHolder> for SVGAnimatedInteger {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedInteger__baseVal>
    fn BaseVal(&self) -> i32 {
        let element = self.element.upcast::<Element>();
        self.number(element.get_attribute_string_value(&self.name).as_deref())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedInteger__baseVal>
    fn SetBaseVal(&self, cx: &mut JSContext, value: i32) {
        let element = self.element.upcast::<Element>();
        let text = match self.part {
            None => value.to_string(),
            Some(part) => {
                let old = element.get_attribute_string_value(&self.name);
                let mut pair = parse_pair(old.as_deref().unwrap_or_default(), parse_integer)
                    .unwrap_or([self.default; 2]);
                pair[part] = value;
                format!("{} {}", pair[0], pair[1])
            },
        };
        element.set_string_attribute(cx, &self.name, text.into());
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedInteger__animVal>
    fn AnimVal(&self) -> i32 {
        let value = drawn_attribute(self.element.upcast(), &self.name);
        self.number(value.as_deref())
    }
}

/// Defines the getters for the attributes of an SVG element that are integers. Each has a default
/// and, if the attribute has two of them, which one it stands for.
macro_rules! svg_integer_attributes {
    ($($getter:ident => $field:ident, $name:literal, $default:literal $(, $part:literal)?;)*) => {
        $(
            fn $getter(
                &self,
                cx: &mut js::context::JSContext,
            ) -> DomRoot<crate::dom::svg::svganimatedinteger::SVGAnimatedInteger> {
                self.$field.or_init(|| {
                    crate::dom::svg::svganimatedinteger::SVGAnimatedInteger::with_default(
                        cx,
                        self.upcast(),
                        html5ever::LocalName::from($name),
                        $default,
                        [$(Some($part),)? None][0],
                    )
                })
            }
        )*
    };
}

pub(crate) use svg_integer_attributes;
