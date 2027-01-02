/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use html5ever::{LocalName, ns};
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use style::attr::parse_double;
use style::str::char_is_whitespace;

use crate::dom::bindings::codegen::Bindings::SVGLengthBinding::{
    SVGLengthConstants, SVGLengthMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};
use crate::dom::svg::svglengthlist::SVGLengthList;
use crate::dom::svg::svgsvgelement::SVGSVGElement;

/// What a percentage is relative to.
/// <https://svgwg.org/svg2-draft/coords.html#Units>
#[derive(Clone, Copy, JSTraceable, MallocSizeOf)]
pub(crate) enum SVGLengthDirection {
    /// The width of the viewport.
    Horizontal,
    /// The height of the viewport.
    Vertical,
    /// The diagonal of the viewport, divided by the square root of two.
    Other,
}

/// A number and one of the units in [`SVGLengthConstants`].
#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) struct Length {
    number: f32,
    unit: u16,
}

/// The units, with how to write them.
const UNITS: [(u16, &str); 10] = [
    (SVGLengthConstants::SVG_LENGTHTYPE_NUMBER, ""),
    (SVGLengthConstants::SVG_LENGTHTYPE_PERCENTAGE, "%"),
    (SVGLengthConstants::SVG_LENGTHTYPE_EMS, "em"),
    (SVGLengthConstants::SVG_LENGTHTYPE_EXS, "ex"),
    (SVGLengthConstants::SVG_LENGTHTYPE_PX, "px"),
    (SVGLengthConstants::SVG_LENGTHTYPE_CM, "cm"),
    (SVGLengthConstants::SVG_LENGTHTYPE_MM, "mm"),
    (SVGLengthConstants::SVG_LENGTHTYPE_IN, "in"),
    (SVGLengthConstants::SVG_LENGTHTYPE_PT, "pt"),
    (SVGLengthConstants::SVG_LENGTHTYPE_PC, "pc"),
];

impl Length {
    pub(crate) fn parse(text: &str) -> Option<Length> {
        let text = text.trim_matches(char_is_whitespace);
        let is_unit = |unit: &str| {
            text.len()
                .checked_sub(unit.len())
                .and_then(|start| text.get(start..))
                .is_some_and(|end| end.eq_ignore_ascii_case(unit))
        };
        // The first unit is empty and always fits, so try the others before it.
        let (unit, name) = UNITS.iter().rev().find(|(_, name)| is_unit(name))?;
        Some(Length {
            number: parse_number(&text[..text.len() - name.len()])?,
            unit: *unit,
        })
    }

    pub(crate) fn write(&self) -> String {
        let name = UNITS
            .iter()
            .find(|(unit, _)| *unit == self.unit)
            .map_or("", |(_, name)| name);
        format!("{}{name}", self.number)
    }
}

pub(crate) fn parse_number(text: &str) -> Option<f32> {
    // These are numbers to Rust, but not to CSS.
    if text.is_empty() ||
        text.ends_with('.') ||
        text.contains(|c: char| !matches!(c, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))
    {
        return None;
    }
    let number = parse_double(text).ok()? as f32;
    number.is_finite().then_some(number)
}

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGLength>
///
/// This only knows which attribute it stands for, and reads and writes that. The exceptions are
/// items of lists, and those that belong to nothing.
#[dom_struct]
pub(crate) struct SVGLength {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    direction: SVGLengthDirection,
    default: &'static str,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
    /// The value, if this does not stand for a whole attribute.
    own: Cell<Option<Length>>,
    /// The list that this is in. Its attribute changes with this.
    list: MutNullableDom<SVGLengthList>,
}

impl SVGLength {
    /// A length that belongs to nothing. Units can depend on `element`.
    pub(crate) fn new_detached(
        cx: &mut JSContext,
        element: &SVGElement,
        length: Length,
    ) -> DomRoot<SVGLength> {
        let name = LocalName::from("");
        let other = SVGLengthDirection::Other;
        let object = SVGLength::new(cx, element, name, other, "0", false);
        object.own.set(Some(length));
        object
    }

    pub(crate) fn is_in_use(&self) -> bool {
        self.own.get().is_none() || self.list.get().is_some()
    }

    pub(crate) fn set_list(&self, list: Option<&SVGLengthList>) {
        self.list.set(list);
    }

    pub(crate) fn contents(&self) -> Length {
        self.own.get().unwrap_or_else(|| self.attribute())
    }

    pub(crate) fn take_over(&self, _: &mut JSContext, length: Length) {
        self.own.set(Some(length));
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        direction: SVGLengthDirection,
        default: &'static str,
        is_animated: bool,
    ) -> DomRoot<SVGLength> {
        reflect_dom_object(
            cx,
            Box::new(SVGLength {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                direction,
                default,
                is_animated,
                own: Default::default(),
                list: Default::default(),
            }),
            &*element.owner_window(),
        )
    }

    fn length(&self, cx: &mut JSContext) -> Length {
        if let Some(list) = self.list.get() {
            list.read(cx);
        }
        self.contents()
    }

    fn attribute(&self) -> Length {
        let element = self.element.upcast::<Element>();
        let value = if self.is_animated {
            drawn_attribute(element, &self.name)
        } else {
            element
                .get_attribute_string_value(&self.name)
                .map(|value| value.to_string())
        };
        value
            .and_then(|value| Length::parse(&value))
            .or_else(|| Length::parse(self.default))
            .expect("The default is a length")
    }

    fn check_writable(&self) -> ErrorResult {
        if self.is_animated {
            return Err(Error::NoModificationAllowed(None));
        }
        match self.list.get() {
            Some(list) => list.check_writable(),
            None => Ok(()),
        }
    }

    fn set_length(&self, cx: &mut JSContext, length: Length) -> ErrorResult {
        self.check_writable()?;
        if self.own.get().is_some() {
            // If the list is not up to date, this may not be in it any more.
            self.length(cx);
            self.own.set(Some(length));
            if let Some(list) = self.list.get() {
                list.write(cx);
            }
            return Ok(());
        }
        let element = self.element.upcast::<Element>();
        let value = element.parse_attribute(&ns!(), &self.name, DOMString::from(length.write()));
        element.set_attribute(cx, &self.name, value);
        Ok(())
    }

    /// How many user units (CSS pixels, as long as nothing is scaled) one of `unit` is.
    fn size_of_unit(&self, cx: &mut JSContext, unit: u16) -> f32 {
        match unit {
            SVGLengthConstants::SVG_LENGTHTYPE_PERCENTAGE => self.percentage_basis(cx) / 100.,
            SVGLengthConstants::SVG_LENGTHTYPE_EMS => self.font_size(cx),
            SVGLengthConstants::SVG_LENGTHTYPE_EXS => self.font_size(cx) / 2.,
            SVGLengthConstants::SVG_LENGTHTYPE_CM => 96. / 2.54,
            SVGLengthConstants::SVG_LENGTHTYPE_MM => 96. / 25.4,
            SVGLengthConstants::SVG_LENGTHTYPE_IN => 96.,
            SVGLengthConstants::SVG_LENGTHTYPE_PT => 96. / 72.,
            SVGLengthConstants::SVG_LENGTHTYPE_PC => 16.,
            _ => 1.,
        }
    }

    fn font_size(&self, cx: &mut JSContext) -> f32 {
        self.element
            .upcast::<Element>()
            .style(cx)
            .map_or(16., |style| style.get_font().font_size.computed_size().px())
    }

    fn percentage_basis(&self, cx: &mut JSContext) -> f32 {
        let node = self.element.upcast::<Node>();
        let viewport = node
            .ancestors()
            .find_map(DomRoot::downcast::<SVGSVGElement>);
        let (width, height) = match viewport {
            Some(viewport) => viewport.view_box_size().unwrap_or_else(|| {
                let rect = viewport.upcast::<Element>().client_rect(cx);
                (rect.size.width as f32, rect.size.height as f32)
            }),
            // The size of an `<svg>` in a page is what layout has made of it.
            None => {
                let rect = self.element.upcast::<Element>().client_rect(cx);
                (rect.size.width as f32, rect.size.height as f32)
            },
        };
        let direction = match self.list.get() {
            Some(list) => list.direction(),
            None => self.direction,
        };
        match direction {
            SVGLengthDirection::Horizontal => width,
            SVGLengthDirection::Vertical => height,
            SVGLengthDirection::Other => ((width * width + height * height) / 2.).sqrt(),
        }
    }

    fn check_unit(unit: u16) -> ErrorResult {
        if UNITS.iter().any(|(known, _)| *known == unit) {
            Ok(())
        } else {
            Err(Error::NotSupported(Some("Unknown unit".into())))
        }
    }
}

impl SVGLengthMethods<crate::DomTypeHolder> for SVGLength {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__unitType>
    fn UnitType(&self, cx: &mut JSContext) -> u16 {
        self.length(cx).unit
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__value>
    fn Value(&self, cx: &mut JSContext) -> Finite<f32> {
        let length = self.length(cx);
        Finite::new(length.number * self.size_of_unit(cx, length.unit)).unwrap_or_default()
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__value>
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> ErrorResult {
        self.set_length(
            cx,
            Length {
                number: *value,
                unit: SVGLengthConstants::SVG_LENGTHTYPE_NUMBER,
            },
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__valueInSpecifiedUnits>
    fn ValueInSpecifiedUnits(&self, cx: &mut JSContext) -> Finite<f32> {
        Finite::wrap(self.length(cx).number)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__valueInSpecifiedUnits>
    fn SetValueInSpecifiedUnits(&self, cx: &mut JSContext, value: Finite<f32>) -> ErrorResult {
        let unit = self.length(cx).unit;
        self.set_length(
            cx,
            Length {
                number: *value,
                unit,
            },
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__valueAsString>
    fn ValueAsString(&self, cx: &mut JSContext) -> DOMString {
        DOMString::from(self.length(cx).write())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__valueAsString>
    fn SetValueAsString(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
        self.check_writable()?;
        let length = Length::parse(&value.str())
            .ok_or_else(|| Error::Syntax(Some("This is not a length".into())))?;
        self.set_length(cx, length)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__newValueSpecifiedUnits>
    fn NewValueSpecifiedUnits(
        &self,
        cx: &mut JSContext,
        unit: u16,
        value: Finite<f32>,
    ) -> Fallible<()> {
        Self::check_unit(unit)?;
        self.set_length(
            cx,
            Length {
                number: *value,
                unit,
            },
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGLength__convertToSpecifiedUnits>
    fn ConvertToSpecifiedUnits(&self, cx: &mut JSContext, unit: u16) -> Fallible<()> {
        self.check_writable()?;
        Self::check_unit(unit)?;
        let value = *self.Value(cx);
        let size = self.size_of_unit(cx, unit);
        let number = value / size;
        if !number.is_finite() {
            return Err(Error::NotSupported(Some(
                "This unit has no size here".into(),
            )));
        }
        self.set_length(cx, Length { number, unit })
    }
}
