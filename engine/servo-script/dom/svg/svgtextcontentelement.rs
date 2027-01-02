/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGTextContentElementBinding::SVGTextContentElementMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::inline_svg;
use crate::dom::svg::svganimatedenumeration::{SVGAnimatedEnumeration, svg_enumeration_attributes};
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGTextContentElement {
    svggraphicselement: SVGGraphicsElement,
    text_length: MutNullableDom<SVGAnimatedLength>,
    length_adjust: MutNullableDom<SVGAnimatedEnumeration>,
}

impl SVGTextContentElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGTextContentElement {
        SVGTextContentElement::new_inherited_with_state(
            ElementState::empty(),
            tag_name,
            prefix,
            document,
        )
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGTextContentElement {
        SVGTextContentElement {
            svggraphicselement: SVGGraphicsElement::new_inherited_with_state(
                state, tag_name, prefix, document,
            ),
            text_length: Default::default(),
            length_adjust: Default::default(),
        }
    }
}

impl SVGTextContentElement {
    /// The characters that are drawn. White space counts as such: a run of it is one space, and
    /// none is left at the start and the end.
    // TODO: This does not look at `white-space` and `display`.
    fn characters(&self) -> Vec<u16> {
        let text = String::from(
            self.upcast::<Node>()
                .GetTextContent()
                .unwrap_or_default(),
        );
        let words: Vec<_> = text
            .split([' ', '\t', '\n', '\r'])
            .filter(|word| !word.is_empty())
            .collect();
        words.join(" ").encode_utf16().collect()
    }

    fn length_of(&self, cx: &mut JSContext, characters: &[u16]) -> Finite<f32> {
        let element = self.upcast::<Element>();
        // So that the styles are those of now.
        element.style(cx);
        // Spaces at the end count here, but not in a drawing.
        let text = String::from_utf16_lossy(characters).replace(' ', "\u{a0}");
        let bounds = inline_svg::text_bounds(cx, element, Some(&text));
        Finite::new(bounds.map_or(0., |(_, _, width, _)| width)).unwrap_or_default()
    }
}

impl SVGTextContentElementMethods<crate::DomTypeHolder> for SVGTextContentElement {
    svg_length_attributes! {
        TextLength => text_length, Horizontal, "0", "textLength";
    }

    svg_enumeration_attributes! {
        LengthAdjust => length_adjust, "lengthAdjust", LENGTH_ADJUSTS, 1;
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getNumberOfChars>
    fn GetNumberOfChars(&self) -> i32 {
        self.characters().len() as i32
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getComputedTextLength>
    // TODO: This does not look at `dx`, and measures text in the style of this element.
    fn GetComputedTextLength(&self, cx: &mut JSContext) -> Finite<f32> {
        self.length_of(cx, &self.characters())
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getSubStringLength>
    fn GetSubStringLength(
        &self,
        cx: &mut JSContext,
        start: u32,
        count: u32,
    ) -> Fallible<Finite<f32>> {
        let characters = self.characters();
        let start = start as usize;
        if start >= characters.len() {
            return Err(Error::IndexSize(None));
        }
        let end = start.saturating_add(count as usize).min(characters.len());
        Ok(self.length_of(cx, &characters[start..end]))
    }
}

impl VirtualMethods for SVGTextContentElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }
}
