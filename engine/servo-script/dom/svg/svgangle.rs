/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::f32::consts::PI;

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGAngleBinding::{SVGAngleConstants, SVGAngleMethods};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};
use crate::dom::svg::svglength::parse_number;

/// A number and one of the units in [`SVGAngleConstants`], or [`TURN`].
#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
struct Angle {
    number: f32,
    unit: u16,
}

/// A unit that is newer than the constants.
const TURN: u16 = 5;

/// The units, with how to write them and how many degrees they are. Longer names come first where
/// one ends with the other.
const UNITS: [(u16, &str, f32); 5] = [
    (SVGAngleConstants::SVG_ANGLETYPE_DEG, "deg", 1.),
    (SVGAngleConstants::SVG_ANGLETYPE_GRAD, "grad", 0.9),
    (SVGAngleConstants::SVG_ANGLETYPE_RAD, "rad", 180. / PI),
    (TURN, "turn", 360.),
    (SVGAngleConstants::SVG_ANGLETYPE_UNSPECIFIED, "", 1.),
];

impl Angle {
    const ZERO: Angle = Angle {
        number: 0.,
        unit: SVGAngleConstants::SVG_ANGLETYPE_UNSPECIFIED,
    };

    fn parse(text: &str) -> Option<Angle> {
        let text = text.trim_ascii().to_ascii_lowercase();
        UNITS.iter().find_map(|(unit, name, _)| {
            let number = parse_number(text.strip_suffix(name)?)?;
            Some(Angle {
                number,
                unit: *unit,
            })
        })
    }

    fn unit(&self) -> (&'static str, f32) {
        let unit = UNITS.iter().find(|(unit, ..)| *unit == self.unit);
        unit.map_or(("", 1.), |(_, name, degrees)| (name, *degrees))
    }

    fn write(&self) -> String {
        format!("{}{}", self.number, self.unit().0)
    }

    fn degrees(&self) -> f32 {
        self.number * self.unit().1
    }

    fn with_degrees(degrees: f32, unit: u16) -> Angle {
        let angle = Angle { number: 0., unit };
        Angle {
            number: degrees / angle.unit().1,
            unit,
        }
    }
}

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAngle>
///
/// Either stands for the attribute `orient` of a `<marker>`, or for nothing.
#[dom_struct]
pub(crate) struct SVGAngle {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    is_attribute: bool,
    /// The value if this stands for nothing.
    own: Cell<Angle>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

impl SVGAngle {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        is_attribute: bool,
        is_animated: bool,
    ) -> DomRoot<SVGAngle> {
        reflect_dom_object(
            cx,
            Box::new(SVGAngle {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                is_attribute,
                own: Cell::new(Angle::ZERO),
                is_animated,
            }),
            &*element.owner_window(),
        )
    }

    fn angle(&self) -> Angle {
        if !self.is_attribute {
            return self.own.get();
        }
        let element = self.element.upcast::<Element>();
        let name = LocalName::from("orient");
        let value = if self.is_animated {
            drawn_attribute(element, &name)
        } else {
            element
                .get_attribute_string_value(&name)
                .map(|value| value.to_string())
        };
        value
            .and_then(|value| Angle::parse(&value))
            .unwrap_or(Angle::ZERO)
    }

    fn set(&self, cx: &mut JSContext, angle: Angle) -> ErrorResult {
        if self.is_animated {
            return Err(Error::NoModificationAllowed(None));
        }
        if !self.is_attribute {
            self.own.set(angle);
            return Ok(());
        }
        let element = self.element.upcast::<Element>();
        element.set_string_attribute(cx, &LocalName::from("orient"), angle.write().into());
        Ok(())
    }

    fn check_unit(unit: u16) -> ErrorResult {
        if (1..=4).contains(&unit) {
            Ok(())
        } else {
            Err(Error::NotSupported(Some("Unknown unit".into())))
        }
    }
}

impl SVGAngleMethods<crate::DomTypeHolder> for SVGAngle {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__unitType>
    fn UnitType(&self) -> u16 {
        match self.angle().unit {
            TURN => SVGAngleConstants::SVG_ANGLETYPE_UNKNOWN,
            unit => unit,
        }
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__value>
    fn Value(&self) -> Finite<f32> {
        let degrees = self.angle().degrees();
        Finite::wrap(degrees.clamp(f32::MIN, f32::MAX))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__value>
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> ErrorResult {
        let unit = self.angle().unit;
        self.set(cx, Angle::with_degrees(*value, unit))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__valueInSpecifiedUnits>
    fn ValueInSpecifiedUnits(&self) -> Finite<f32> {
        Finite::wrap(self.angle().number)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__valueInSpecifiedUnits>
    fn SetValueInSpecifiedUnits(&self, cx: &mut JSContext, value: Finite<f32>) -> ErrorResult {
        let unit = self.angle().unit;
        self.set(
            cx,
            Angle {
                number: *value,
                unit,
            },
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__valueAsString>
    fn ValueAsString(&self) -> DOMString {
        self.angle().write().into()
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__valueAsString>
    fn SetValueAsString(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
        if self.is_animated {
            return Err(Error::NoModificationAllowed(None));
        }
        let angle = Angle::parse(&value.str())
            .ok_or_else(|| Error::Syntax(Some("This is not an angle".into())))?;
        self.set(cx, angle)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__newValueSpecifiedUnits>
    fn NewValueSpecifiedUnits(
        &self,
        cx: &mut JSContext,
        unit: u16,
        value: Finite<f32>,
    ) -> Fallible<()> {
        Self::check_unit(unit)?;
        self.set(
            cx,
            Angle {
                number: *value,
                unit,
            },
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAngle__convertToSpecifiedUnits>
    fn ConvertToSpecifiedUnits(&self, cx: &mut JSContext, unit: u16) -> Fallible<()> {
        Self::check_unit(unit)?;
        let degrees = self.angle().degrees();
        self.set(cx, Angle::with_degrees(degrees, unit))
    }
}
