/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAnimatedEnumerationBinding::SVGAnimatedEnumerationMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};

/// The keywords of an attribute, with their numbers in the constants of its interface.
pub(crate) type Keywords = &'static [(u16, &'static str)];

pub(crate) const UNIT_TYPES: Keywords = &[(1, "userSpaceOnUse"), (2, "objectBoundingBox")];
pub(crate) const SPREAD_METHODS: Keywords = &[(1, "pad"), (2, "reflect"), (3, "repeat")];
pub(crate) const LENGTH_ADJUSTS: Keywords = &[(1, "spacing"), (2, "spacingAndGlyphs")];
pub(crate) const PATH_METHODS: Keywords = &[(1, "align"), (2, "stretch")];
pub(crate) const PATH_SPACINGS: Keywords = &[(1, "auto"), (2, "exact")];
pub(crate) const PATH_SIDES: Keywords = &[(1, "left"), (2, "right")];
pub(crate) const MARKER_UNITS: Keywords = &[(1, "userSpaceOnUse"), (2, "strokeWidth")];
pub(crate) const BLEND_MODES: Keywords = &[
    (1, "normal"),
    (2, "multiply"),
    (3, "screen"),
    (4, "darken"),
    (5, "lighten"),
    (6, "overlay"),
    (7, "color-dodge"),
    (8, "color-burn"),
    (9, "hard-light"),
    (10, "soft-light"),
    (11, "difference"),
    (12, "exclusion"),
    (13, "hue"),
    (14, "saturation"),
    (15, "color"),
    (16, "luminosity"),
];
pub(crate) const COLOR_MATRIX_TYPES: Keywords = &[
    (1, "matrix"),
    (2, "saturate"),
    (3, "hueRotate"),
    (4, "luminanceToAlpha"),
];
pub(crate) const TRANSFER_TYPES: Keywords = &[
    (1, "identity"),
    (2, "table"),
    (3, "discrete"),
    (4, "linear"),
    (5, "gamma"),
];
pub(crate) const COMPOSITE_OPERATORS: Keywords = &[
    (1, "over"),
    (2, "in"),
    (3, "out"),
    (4, "atop"),
    (5, "xor"),
    (6, "arithmetic"),
];
pub(crate) const EDGE_MODES: Keywords = &[(1, "duplicate"), (2, "wrap"), (3, "none")];
pub(crate) const CHANNELS: Keywords = &[(1, "R"), (2, "G"), (3, "B"), (4, "A")];
pub(crate) const MORPHOLOGY_OPERATORS: Keywords = &[(1, "erode"), (2, "dilate")];
pub(crate) const TURBULENCE_TYPES: Keywords = &[(1, "fractalNoise"), (2, "turbulence")];
pub(crate) const STITCH_OPTIONS: Keywords = &[(1, "stitch"), (2, "noStitch")];
/// Everything else in `orient` counts as an angle.
pub(crate) const MARKER_ORIENTS: Keywords =
    &[(1, "auto"), (2, "0"), (3, "auto-start-reverse")];

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedEnumeration>
///
/// This only knows which attribute it stands for, and reads and writes that.
#[dom_struct]
pub(crate) struct SVGAnimatedEnumeration {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    #[no_trace]
    #[ignore_malloc_size_of = "static"]
    keywords: Keywords,
    default: u16,
}

impl SVGAnimatedEnumeration {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        keywords: Keywords,
        default: u16,
    ) -> DomRoot<SVGAnimatedEnumeration> {
        reflect_dom_object(
            cx,
            Box::new(SVGAnimatedEnumeration {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                keywords,
                default,
            }),
            &*element.owner_window(),
        )
    }

    fn number(&self, value: Option<&str>) -> u16 {
        self.keywords
            .iter()
            .find(|(_, keyword)| Some(*keyword) == value)
            .map_or(self.default, |(number, _)| *number)
    }
}

impl SVGAnimatedEnumerationMethods<crate::DomTypeHolder> for SVGAnimatedEnumeration {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedEnumeration__baseVal>
    fn BaseVal(&self) -> u16 {
        let element = self.element.upcast::<Element>();
        self.number(element.get_attribute_string_value(&self.name).as_deref())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedEnumeration__baseVal>
    fn SetBaseVal(&self, cx: &mut JSContext, value: u16) -> ErrorResult {
        let Some((_, keyword)) = self.keywords.iter().find(|(number, _)| *number == value) else {
            return Err(Error::Type(c"This attribute has no such value".into()));
        };
        // The angle in `orient` stays if it is one already.
        if self.name == LocalName::from("orient") && value == 2 && self.BaseVal() == 2 {
            return Ok(());
        }
        let element = self.element.upcast::<Element>();
        element.set_string_attribute(cx, &self.name, (*keyword).into());
        Ok(())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimatedEnumeration__animVal>
    fn AnimVal(&self) -> u16 {
        let value = drawn_attribute(self.element.upcast(), &self.name);
        self.number(value.as_deref())
    }
}

/// Defines the getters for the attributes of an SVG element that are keywords.
macro_rules! svg_enumeration_attributes {
    ($($getter:ident => $field:ident, $name:literal, $keywords:ident, $default:literal;)*) => {
        $(
            fn $getter(
                &self,
                cx: &mut js::context::JSContext,
            ) -> DomRoot<crate::dom::svg::svganimatedenumeration::SVGAnimatedEnumeration> {
                self.$field.or_init(|| {
                    crate::dom::svg::svganimatedenumeration::SVGAnimatedEnumeration::new(
                        cx,
                        self.upcast(),
                        html5ever::LocalName::from($name),
                        crate::dom::svg::svganimatedenumeration::$keywords,
                        $default,
                    )
                })
            }
        )*
    };
}

pub(crate) use svg_enumeration_attributes;
