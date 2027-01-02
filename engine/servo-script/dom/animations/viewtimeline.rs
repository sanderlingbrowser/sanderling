/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: a timeline that follows an element through the box that scrolls it, for scripts.

use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};
use style::parser::Parse;
use style::stylesheets::CssRuleType;
use style::values::computed::ToComputedValue;
use style::values::computed::animation::{ScrollAxis, ViewTimelineInset};
use style::values::specified::animation::ViewTimelineInset as SpecifiedInset;
use style_traits::ParsingMode;

use crate::css::css::parser_context_for_document;
use crate::dom::bindings::codegen::Bindings::ViewTimelineBinding::{
    ViewTimelineMethods, ViewTimelineOptions,
};
use crate::dom::bindings::codegen::UnionTypes::{
    CSSNumericValueOrCSSKeywordValue,
    StringOrCSSNumericValueOrCSSKeywordValueSequence as Inset,
};
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::element::Element;
use crate::dom::scrolltimeline::{ScrollTimeline, computed_axis};
use crate::dom::window::Window;

/// <https://drafts.csswg.org/scroll-animations-1/#viewtimeline>
#[dom_struct]
pub(crate) struct ViewTimeline {
    scroll_timeline: ScrollTimeline,
    subject: Dom<Element>,
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    inset: ViewTimelineInset,
}

impl ViewTimeline {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        subject: &Element,
        axis: ScrollAxis,
        inset: ViewTimelineInset,
    ) -> DomRoot<Self> {
        let timeline = Self {
            scroll_timeline: ScrollTimeline::new_inherited(window, None, axis),
            subject: Dom::from_ref(subject),
            inset,
        };
        reflect_dom_object_with_proto(cx, Box::new(timeline), window, proto)
    }

    pub(crate) fn subject_and_inset(&self) -> (DomRoot<Element>, ViewTimelineInset) {
        (self.subject.as_rooted(), self.inset.clone())
    }

    fn offset(&self, cx: &mut JSContext, is_start: bool) -> DomRoot<CSSNumericValue> {
        let timeline = self.upcast::<ScrollTimeline>();
        let (start, end) = timeline
            .geometry(cx)
            .map_or((0., 0.), |geometry| geometry.whole());
        let value = if is_start { start } else { end };
        DomRoot::upcast(CSSUnitValue::new(cx, timeline.window(), None, value, "px"))
    }
}

impl ViewTimelineMethods<crate::DomTypeHolder> for ViewTimeline {
    /// <https://drafts.csswg.org/scroll-animations-1/#dom-viewtimeline-viewtimeline>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &ViewTimelineOptions,
    ) -> Fallible<DomRoot<Self>> {
        let text = match &options.inset {
            Inset::String(text) => text.to_string(),
            Inset::CSSNumericValueOrCSSKeywordValueSequence(values) => {
                let texts: Vec<_> = values
                    .iter()
                    .map(|value| match value {
                        CSSNumericValueOrCSSKeywordValue::CSSNumericValue(value) => value
                            .as_unit_value()
                            .map(CSSUnitValue::text)
                            .unwrap_or_default(),
                        CSSNumericValueOrCSSKeywordValue::CSSKeywordValue(value) => value.text(),
                    })
                    .collect();
                texts.join(" ")
            },
        };
        let document = window.Document();
        let inset = {
            let url = document.url().into_url().into();
            let context =
                parser_context_for_document(&document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
            let mut input = Parser::new(&text);
            input
                .parse_entirely(|input| SpecifiedInset::parse(&context, input))
                .map_err(|_| Error::Type(c"Not an inset".to_owned()))?
        };
        let inset = style::values::computed::Context::for_media_query_evaluation(
            window.layout().device(),
            document.quirks_mode(),
            |context| inset.to_computed_value(context),
        );
        let axis = computed_axis(options.axis);
        let timeline = Self::new(cx, window, proto, &options.subject, axis, inset);
        timeline.upcast::<ScrollTimeline>().geometry(cx);
        Ok(timeline)
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-viewtimeline-subject>
    fn Subject(&self) -> DomRoot<Element> {
        self.subject.as_rooted()
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-viewtimeline-startoffset>
    fn StartOffset(&self, cx: &mut JSContext) -> DomRoot<CSSNumericValue> {
        self.offset(cx, true)
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-viewtimeline-endoffset>
    fn EndOffset(&self, cx: &mut JSContext) -> DomRoot<CSSNumericValue> {
        self.offset(cx, false)
    }
}
