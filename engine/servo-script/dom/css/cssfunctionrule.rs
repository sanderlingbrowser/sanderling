/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::properties_and_values::rule::Descriptors;
use style::shared_lock::{Locked, SharedRwLockReadGuard, ToCssWithGuard};
use style::stylesheets::{CssRuleType, CssRules, FunctionRule};
use style_traits::ToCss;

use super::cssgroupingrule::CSSGroupingRule;
use super::cssrule::SpecificCSSRule;
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSFunctionRuleBinding::{
    CSSFunctionRuleMethods, FunctionParameter,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;

/// Added for Sanderling: a `@function` rule.
#[dom_struct]
pub(crate) struct CSSFunctionRule {
    css_grouping_rule: CSSGroupingRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    function_rule: RefCell<Arc<FunctionRule>>,
}

impl CSSFunctionRule {
    pub(crate) fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        functionrule: Arc<FunctionRule>,
    ) -> CSSFunctionRule {
        CSSFunctionRule {
            css_grouping_rule: CSSGroupingRule::new_inherited(parent_rule, parent_stylesheet),
            function_rule: RefCell::new(functionrule),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        functionrule: Arc<FunctionRule>,
    ) -> DomRoot<CSSFunctionRule> {
        reflect_dom_object(
            cx,
            Box::new(CSSFunctionRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                functionrule,
            )),
            window,
        )
    }

    pub(crate) fn clone_rules(&self) -> Arc<Locked<CssRules>> {
        self.function_rule.borrow().rules.clone()
    }

    pub(crate) fn update_rule(
        &self,
        functionrule: Arc<FunctionRule>,
        guard: &SharedRwLockReadGuard,
    ) {
        self.css_grouping_rule
            .update_rules(&functionrule.rules, guard);
        *self.function_rule.borrow_mut() = functionrule;
    }
}

impl SpecificCSSRule for CSSFunctionRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::Function
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_grouping_rule.shared_lock().read();
        self.function_rule.borrow().to_css_string(&guard).into()
    }
}

impl CSSFunctionRuleMethods<crate::DomTypeHolder> for CSSFunctionRule {
    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctionrule-name>
    fn Name(&self) -> DOMString {
        format!("--{}", self.function_rule.borrow().prelude.name).into()
    }

    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctionrule-getparameters>
    fn GetParameters(&self) -> Vec<FunctionParameter> {
        self.function_rule
            .borrow()
            .prelude
            .parameters
            .iter()
            .map(|parameter| FunctionParameter {
                name: format!("--{}", parameter.name).into(),
                type_: type_of(&parameter.descriptors),
                defaultValue: parameter
                    .default
                    .as_ref()
                    .map(|value| value.to_css_string().into()),
            })
            .collect()
    }

    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctionrule-returntype>
    fn ReturnType(&self) -> DOMString {
        type_of(&self.function_rule.borrow().prelude.returns)
    }
}

fn type_of(descriptors: &Descriptors) -> DOMString {
    descriptors
        .syntax
        .as_ref()
        .and_then(|syntax| syntax.specified_string())
        .unwrap_or("*")
        .into()
}
