/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGPreserveAspectRatioBinding::{
    SVGPreserveAspectRatioConstants, SVGPreserveAspectRatioMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::{SVGElement, drawn_attribute};

/// The keywords for `align`. The first has the number 1.
const ALIGNS: [&str; 10] = [
    "none", "xMinYMin", "xMidYMin", "xMaxYMin", "xMinYMid", "xMidYMid", "xMaxYMid", "xMinYMax",
    "xMidYMax", "xMaxYMax",
];
/// The same for `meetOrSlice`.
const FITS: [&str; 2] = ["meet", "slice"];

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGPreserveAspectRatio>
///
/// This only knows which element it belongs to, and reads and writes its attribute.
#[dom_struct]
pub(crate) struct SVGPreserveAspectRatio {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

impl SVGPreserveAspectRatio {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        is_animated: bool,
    ) -> DomRoot<SVGPreserveAspectRatio> {
        reflect_dom_object(
            cx,
            Box::new(SVGPreserveAspectRatio {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                is_animated,
            }),
            &*element.owner_window(),
        )
    }

    fn numbers(&self) -> (u16, u16) {
        let element = self.element.upcast::<Element>();
        let name = LocalName::from("preserveAspectRatio");
        let value = if self.is_animated {
            drawn_attribute(element, &name)
        } else {
            element
                .get_attribute_string_value(&name)
                .map(|value| value.to_string())
        };
        value.and_then(|value| parse(&value)).unwrap_or((
            SVGPreserveAspectRatioConstants::SVG_PRESERVEASPECTRATIO_XMIDYMID,
            SVGPreserveAspectRatioConstants::SVG_MEETORSLICE_MEET,
        ))
    }

    fn set(
        &self,
        cx: &mut JSContext,
        change: impl FnOnce((u16, u16)) -> (u16, u16),
    ) -> ErrorResult {
        if self.is_animated {
            return Err(Error::NoModificationAllowed(None));
        }
        let (align, fit) = change(self.numbers());
        let keyword = |keywords: &[&'static str], number: u16| {
            let index = usize::from(number).checked_sub(1)?;
            keywords.get(index).copied()
        };
        let (Some(align), Some(fit)) = (keyword(&ALIGNS, align), keyword(&FITS, fit)) else {
            return Err(Error::NotSupported(None));
        };
        self.element.upcast::<Element>().set_string_attribute(
            cx,
            &LocalName::from("preserveAspectRatio"),
            format!("{align} {fit}").into(),
        );
        Ok(())
    }
}

fn parse(value: &str) -> Option<(u16, u16)> {
    let number = |keywords: &[&str], word: &str| {
        let index = keywords.iter().position(|keyword| *keyword == word)?;
        Some(index as u16 + 1)
    };
    let mut words = value.split_ascii_whitespace();
    let align = number(&ALIGNS, words.next()?)?;
    let fit = match words.next() {
        Some(word) => number(&FITS, word)?,
        None => SVGPreserveAspectRatioConstants::SVG_MEETORSLICE_MEET,
    };
    words.next().is_none().then_some((align, fit))
}

impl SVGPreserveAspectRatioMethods<crate::DomTypeHolder> for SVGPreserveAspectRatio {
    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGPreserveAspectRatio__align>
    fn Align(&self) -> u16 {
        self.numbers().0
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGPreserveAspectRatio__align>
    fn SetAlign(&self, cx: &mut JSContext, value: u16) -> ErrorResult {
        self.set(cx, |(_, fit)| (value, fit))
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGPreserveAspectRatio__meetOrSlice>
    fn MeetOrSlice(&self) -> u16 {
        self.numbers().1
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGPreserveAspectRatio__meetOrSlice>
    fn SetMeetOrSlice(&self, cx: &mut JSContext, value: u16) -> ErrorResult {
        self.set(cx, |(align, _)| (align, value))
    }
}
