/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use cssparser::Parser as CssParser;
use js::context::{JSContext, NoGC};
use script_bindings::dom::MutNullableDom;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::font_face::{DescriptorId, parse_font_face_block};
use style::shared_lock::{Locked, ToCssWithGuard};
use style::stylesheets::{CssRuleType, FontFaceRule};
use style_traits::{ParsingMode, ToCss};

use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstylesheet::CSSStyleSheet;
use crate::css::css::parser_context_for_document;
use crate::dom::bindings::codegen::Bindings::CSSFontFaceRuleBinding::CSSFontFaceRuleMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::cssfontfacedescriptors::CSSFontFaceDescriptors;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct CSSFontFaceRule {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    font_face_rule: RefCell<Arc<Locked<FontFaceRule>>>,
    descriptors: MutNullableDom<CSSFontFaceDescriptors>,
}

impl CSSFontFaceRule {
    fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        fontfacerule: Arc<Locked<FontFaceRule>>,
    ) -> CSSFontFaceRule {
        CSSFontFaceRule {
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            font_face_rule: RefCell::new(fontfacerule),
            descriptors: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        fontfacerule: Arc<Locked<FontFaceRule>>,
    ) -> DomRoot<CSSFontFaceRule> {
        reflect_dom_object(
            cx,
            Box::new(CSSFontFaceRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                fontfacerule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(&self, fontfacerule: Arc<Locked<FontFaceRule>>) {
        *self.font_face_rule.borrow_mut() = fontfacerule;
    }

    /// Retrieve the value of a given descriptor in the `@font-face` rule.
    pub(crate) fn get_descriptor(&self, descriptor_id: DescriptorId) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let mut result = String::new();
        self.font_face_rule
            .borrow()
            .read_with(&guard)
            .descriptors
            .get(descriptor_id, &mut result)
            .expect("Writing to a string should never fail");

        result.into()
    }

    /// Sanderling: sets a descriptor, or takes it away if `value` is empty. Values that are not
    /// valid change nothing.
    pub(crate) fn set_descriptor(&self, no_gc: &NoGC, id: DescriptorId, value: &str) {
        self.css_rule.parent_stylesheet().will_modify(no_gc);
        let has_changed = {
            let window = self.css_rule.global();
            let document = window.as_window().Document();
            let url = document.url().into_url().into();
            let context = parser_context_for_document(
                &document,
                CssRuleType::FontFace,
                ParsingMode::DEFAULT,
                &url,
            );
            let rule = self.font_face_rule.borrow();
            let mut guard = self.css_rule.shared_lock().write();
            let descriptors = &mut rule.write_with(&mut guard).descriptors;
            if value.trim_ascii().is_empty() {
                descriptors.remove(id)
            } else {
                descriptors
                    .set(id, &context, &mut CssParser::new(value))
                    .unwrap_or(false)
            }
        };
        if has_changed {
            self.css_rule
                .parent_stylesheet()
                .notify_invalidations(no_gc);
        }
    }

    /// Sanderling: all descriptors as text, without the rule around them.
    pub(crate) fn descriptors_text(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let text = self
            .font_face_rule
            .borrow()
            .read_with(&guard)
            .descriptors
            .to_css_string();
        text.trim_ascii_end().into()
    }

    /// Sanderling: replaces all descriptors.
    pub(crate) fn set_descriptors_text(&self, no_gc: &NoGC, text: &str) {
        self.css_rule.parent_stylesheet().will_modify(no_gc);
        {
            let window = self.css_rule.global();
            let document = window.as_window().Document();
            let url = document.url().into_url().into();
            let context = parser_context_for_document(
                &document,
                CssRuleType::FontFace,
                ParsingMode::DEFAULT,
                &url,
            );
            let rule = self.font_face_rule.borrow();
            let mut guard = self.css_rule.shared_lock().write();
            let rule = rule.write_with(&mut guard);
            rule.descriptors = parse_font_face_block(
                &context,
                &mut CssParser::new(text),
                rule.source_location.clone(),
            )
            .descriptors;
        }
        self.css_rule
            .parent_stylesheet()
            .notify_invalidations(no_gc);
    }

    pub(crate) fn css_rule(&self) -> &CSSRule {
        &self.css_rule
    }

    /// Return the value n'th existing descriptor in the `@font-face` rule.
    pub(crate) fn get_descriptor_by_index(&self, index: u32) -> Option<DOMString> {
        let guard = self.css_rule.shared_lock().read();
        let descriptor_id_at_index = self
            .font_face_rule
            .borrow()
            .read_with(&guard)
            .descriptors
            .at(index as usize)?;
        Some(self.get_descriptor(descriptor_id_at_index))
    }

    /// Return the number of descriptors in this `@font-face` rule.
    pub(crate) fn descriptor_length(&self) -> usize {
        let guard = self.css_rule.shared_lock().read();
        self.font_face_rule
            .borrow()
            .read_with(&guard)
            .descriptors
            .len()
    }
}

impl SpecificCSSRule for CSSFontFaceRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::FontFace
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.font_face_rule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }
}

impl CSSFontFaceRuleMethods<crate::DomTypeHolder> for CSSFontFaceRule {
    fn Style(&self, cx: &mut JSContext) -> DomRoot<CSSFontFaceDescriptors> {
        self.descriptors.or_init(|| {
            let global = self.css_rule.global();
            CSSFontFaceDescriptors::new(cx, &global, self)
        })
    }
}
