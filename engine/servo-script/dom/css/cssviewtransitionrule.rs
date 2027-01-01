/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::MutableHandleValue;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::shared_lock::ToCssWithGuard;
use style::stylesheets::{CssRuleType, ViewTransitionRule};
use style_traits::ToCss;

use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSViewTransitionRuleBinding::CSSViewTransitionRuleMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::utils::to_frozen_array;
use crate::dom::types::CSSGroupingRule;
use crate::dom::window::Window;

/// Added for Sanderling: <https://drafts.csswg.org/css-view-transitions-2/#cssviewtransitionrule>
#[dom_struct]
pub(crate) struct CSSViewTransitionRule {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    view_transition_rule: RefCell<Arc<ViewTransitionRule>>,
}

impl CSSViewTransitionRule {
    pub(crate) fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        rule: Arc<ViewTransitionRule>,
    ) -> CSSViewTransitionRule {
        CSSViewTransitionRule {
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            view_transition_rule: RefCell::new(rule),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        rule: Arc<ViewTransitionRule>,
    ) -> DomRoot<CSSViewTransitionRule> {
        reflect_dom_object(
            cx,
            Box::new(CSSViewTransitionRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(&self, rule: Arc<ViewTransitionRule>) {
        *self.view_transition_rule.borrow_mut() = rule;
    }
}

impl SpecificCSSRule for CSSViewTransitionRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::ViewTransition
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.view_transition_rule
            .borrow()
            .to_css_string(&guard)
            .into()
    }
}

impl CSSViewTransitionRuleMethods<crate::DomTypeHolder> for CSSViewTransitionRule {
    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-cssviewtransitionrule-navigation>
    fn Navigation(&self) -> DOMString {
        let rule = self.view_transition_rule.borrow();
        (rule.descriptors.navigation)
            .map(|navigation| navigation.to_css_string().into())
            .unwrap_or_default()
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-cssviewtransitionrule-types>
    fn Types(&self, cx: &mut JSContext, retval: MutableHandleValue) {
        let types: Vec<DOMString> = (self.view_transition_rule.borrow().descriptors.types)
            .iter()
            .flat_map(|types| types.iter())
            .map(|name| DOMString::from(&*name.0))
            .collect();
        to_frozen_array(cx, types.as_slice(), retval)
    }
}
