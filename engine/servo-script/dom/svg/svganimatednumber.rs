/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedNumberBinding::SVGAnimatedNumberMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};
use crate::dom::svg::svglength::parse_number;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedNumber>
///
/// This only knows which attribute it stands for, and reads and writes that. The `offset` of a
/// color can be a percentage.
#[dom_struct]
pub(crate) struct SVGAnimatedNumber {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    default: f32,
    /// Which of the two numbers of the attribute this is, if it has two.
    part: Option<usize>,
}

impl SVGAnimatedNumber {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
    ) -> DomRoot<SVGAnimatedNumber> {
        Self::with_default(cx, element, name, 0., None)
    }

    pub(crate) fn with_default(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        default: f32,
        part: Option<usize>,
    ) -> DomRoot<SVGAnimatedNumber> {
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedNumber {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                default,
                part,
            }),
            &*element.owner_window(),
        )
    }

    fn number(&self, value: Option<&str>) -> Finite<f32> {
        let value = value.unwrap_or_default();
        if let Some(part) = self.part {
            return Finite::wrap(parse_pair(value, parse_number).map_or(self.default, |pair| pair[part]));
        }
        let number = match value.trim_ascii().strip_suffix('%') {
            Some(number) if &*self.name == "offset" => {
                parse_number(number).map(|number| number / 100.)
            },
            _ => parse_number(value.trim_ascii()),
        };
        Finite::wrap(number.unwrap_or(self.default))
    }
}

impl SVGAnimatedNumberMethods<crate::DomTypeHolder> for SVGAnimatedNumber {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedNumber__baseVal>
    fn BaseVal(&self) -> Finite<f32> {
        let element = self.element.upcast::<Element>();
        self.number(element.get_attribute_string_value(&self.name).as_deref())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedNumber__baseVal>
    fn SetBaseVal(&self, cx: &mut JSContext, value: Finite<f32>) {
        let element = self.element.upcast::<Element>();
        let text = match self.part {
            None => value.to_string(),
            Some(part) => {
                let old = element.get_attribute_string_value(&self.name);
                let mut pair = parse_pair(old.as_deref().unwrap_or_default(), parse_number)
                    .unwrap_or([self.default; 2]);
                pair[part] = *value;
                format!("{} {}", pair[0], pair[1])
            },
        };
        element.set_string_attribute(cx, &self.name, text.into());
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedNumber__animVal>
    fn AnimVal(&self) -> Finite<f32> {
        let value = drawn_attribute(self.element.upcast(), &self.name);
        self.number(value.as_deref())
    }
}

/// Parses one or two values. The second is the same as the first if it is not there.
pub(crate) fn parse_pair<T: Copy>(text: &str, parse: impl Fn(&str) -> Option<T>) -> Option<[T; 2]> {
    let (first, second) = match text.trim_ascii().split_once([',', ' ', '\t', '\n', '\r']) {
        None => (text, None),
        Some((first, rest)) => {
            let rest = rest.trim_ascii();
            (first, Some(rest.strip_prefix(',').unwrap_or(rest)))
        },
    };
    let first = parse(first.trim_ascii())?;
    let second = match second {
        None => first,
        Some(second) => parse(second.trim_ascii())?,
    };
    Some([first, second])
}

/// Defines the getters for the attributes of an SVG element that are numbers. Each has a default
/// and, if the attribute has two of them, which one it stands for.
macro_rules! svg_number_attributes {
    ($($getter:ident => $field:ident, $name:literal, $default:literal $(, $part:literal)?;)*) => {
        $(
            fn $getter(
                &self,
                cx: &mut js::context::JSContext,
            ) -> DomRoot<crate::dom::svg::svganimatednumber::SVGAnimatedNumber> {
                self.$field.or_init(|| {
                    crate::dom::svg::svganimatednumber::SVGAnimatedNumber::with_default(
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

pub(crate) use svg_number_attributes;
