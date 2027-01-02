/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `@counter-style` rules for scripts.

use std::cell::RefCell;

use cssparser::Parser as CssParser;
use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::counter_style::{CounterStyleRule, DescriptorId, parse_counter_style_name_definition};
use style::shared_lock::{Locked, ToCssWithGuard};
use style::stylesheets::CssRuleType;
use style_traits::{ParsingMode, ToCss};

use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstylesheet::CSSStyleSheet;
use crate::css::css::parser_context_for_document;
use crate::dom::bindings::codegen::Bindings::CSSCounterStyleRuleBinding::CSSCounterStyleRuleMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/css-counter-styles-3/#csscounterstylerule>
#[dom_struct]
pub(crate) struct CSSCounterStyleRule {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    counter_style_rule: RefCell<Arc<Locked<CounterStyleRule>>>,
}

impl CSSCounterStyleRule {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        counter_style_rule: Arc<Locked<CounterStyleRule>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
                counter_style_rule: RefCell::new(counter_style_rule),
            }),
            window,
        )
    }

    pub(crate) fn update_rule(&self, rule: Arc<Locked<CounterStyleRule>>) {
        *self.counter_style_rule.borrow_mut() = rule;
    }

    fn descriptor(&self, id: DescriptorId) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let mut text = String::new();
        self.counter_style_rule
            .borrow()
            .read_with(&guard)
            .descriptors()
            .get(id, &mut text)
            .expect("Writing to a string should never fail");
        text.into()
    }

    /// Values that are not valid change nothing.
    fn set_descriptor(&self, no_gc: &NoGC, id: DescriptorId, value: DOMString) {
        self.css_rule.parent_stylesheet().will_modify(no_gc);
        let has_changed = {
            let window = self.css_rule.global();
            let document = window.as_window().Document();
            let url = document.url().into_url().into();
            let context = parser_context_for_document(
                &document,
                CssRuleType::CounterStyle,
                ParsingMode::DEFAULT,
                &url,
            );
            let value = value.str();
            let mut guard = self.css_rule.shared_lock().write();
            self.counter_style_rule
                .borrow()
                .write_with(&mut guard)
                .set_descriptor(id, &context, &mut CssParser::new(&value))
                .unwrap_or(false)
        };
        if has_changed {
            self.css_rule
                .parent_stylesheet()
                .notify_invalidations(no_gc);
        }
    }
}

impl SpecificCSSRule for CSSCounterStyleRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::CounterStyle
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.counter_style_rule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }
}

impl CSSCounterStyleRuleMethods<crate::DomTypeHolder> for CSSCounterStyleRule {
    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-name>
    fn Name(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let rule = self.counter_style_rule.borrow();
        rule.read_with(&guard).name().to_css_string().into()
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-name>
    fn SetName(&self, no_gc: &NoGC, value: DOMString) {
        let name = CssParser::new(&value.str()).parse_entirely(parse_counter_style_name_definition);
        let Ok(name) = name else {
            return;
        };
        self.css_rule.parent_stylesheet().will_modify(no_gc);
        {
            let mut guard = self.css_rule.shared_lock().write();
            self.counter_style_rule
                .borrow()
                .write_with(&mut guard)
                .set_name(name);
        }
        self.css_rule
            .parent_stylesheet()
            .notify_invalidations(no_gc);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-system>
    fn System(&self) -> DOMString {
        self.descriptor(DescriptorId::System)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-system>
    fn SetSystem(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::System, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-symbols>
    fn Symbols(&self) -> DOMString {
        self.descriptor(DescriptorId::Symbols)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-symbols>
    fn SetSymbols(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Symbols, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-additivesymbols>
    fn AdditiveSymbols(&self) -> DOMString {
        self.descriptor(DescriptorId::AdditiveSymbols)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-additivesymbols>
    fn SetAdditiveSymbols(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::AdditiveSymbols, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-negative>
    fn Negative(&self) -> DOMString {
        self.descriptor(DescriptorId::Negative)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-negative>
    fn SetNegative(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Negative, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-prefix>
    fn Prefix(&self) -> DOMString {
        self.descriptor(DescriptorId::Prefix)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-prefix>
    fn SetPrefix(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Prefix, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-suffix>
    fn Suffix(&self) -> DOMString {
        self.descriptor(DescriptorId::Suffix)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-suffix>
    fn SetSuffix(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Suffix, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-range>
    fn Range(&self) -> DOMString {
        self.descriptor(DescriptorId::Range)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-range>
    fn SetRange(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Range, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-pad>
    fn Pad(&self) -> DOMString {
        self.descriptor(DescriptorId::Pad)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-pad>
    fn SetPad(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Pad, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-speakas>
    fn SpeakAs(&self) -> DOMString {
        self.descriptor(DescriptorId::SpeakAs)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-speakas>
    fn SetSpeakAs(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::SpeakAs, value);
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-fallback>
    fn Fallback(&self) -> DOMString {
        self.descriptor(DescriptorId::Fallback)
    }

    /// <https://drafts.csswg.org/css-counter-styles-3/#dom-csscounterstylerule-fallback>
    fn SetFallback(&self, no_gc: &NoGC, value: DOMString) {
        self.set_descriptor(no_gc, DescriptorId::Fallback, value);
    }
}
