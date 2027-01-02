/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what scripts see of `@position-try`.

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::shared_lock::{Locked, SharedRwLockReadGuard, ToCssWithGuard};
use style::stylesheets::{CssRuleType, PositionTryRule};
use style_traits::ToCss;

use super::csspositiontrydescriptors::CSSPositionTryDescriptors;
use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstyledeclaration::CSSStyleDeclaration;
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSPositionTryRuleBinding::CSSPositionTryRuleMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct CSSPositionTryRule {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    position_try_rule: RefCell<Arc<Locked<PositionTryRule>>>,
    descriptors: MutNullableDom<CSSPositionTryDescriptors>,
}

impl CSSPositionTryRule {
    pub(crate) fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        position_try_rule: Arc<Locked<PositionTryRule>>,
    ) -> Self {
        Self {
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            position_try_rule: RefCell::new(position_try_rule),
            descriptors: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        position_try_rule: Arc<Locked<PositionTryRule>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(
                parent_rule,
                parent_stylesheet,
                position_try_rule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(
        &self,
        position_try_rule: Arc<Locked<PositionTryRule>>,
        guard: &SharedRwLockReadGuard,
    ) {
        if let Some(ref style_decl) = self.descriptors.get() {
            style_decl
                .upcast::<CSSStyleDeclaration>()
                .update_property_declaration_block(&position_try_rule.read_with(guard).block);
        }
        *self.position_try_rule.borrow_mut() = position_try_rule;
    }
}

impl SpecificCSSRule for CSSPositionTryRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::PositionTry
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.position_try_rule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }
}

impl CSSPositionTryRuleMethods<crate::DomTypeHolder> for CSSPositionTryRule {
    /// <https://drafts.csswg.org/css-anchor-position-1/#dom-csspositiontryrule-name>
    fn Name(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let rule = self.position_try_rule.borrow();
        rule.read_with(&guard).name.to_css_string().into()
    }

    /// <https://drafts.csswg.org/css-anchor-position-1/#dom-csspositiontryrule-style>
    fn Style(&self, cx: &mut JSContext) -> DomRoot<CSSPositionTryDescriptors> {
        self.descriptors.or_init(|| {
            let guard = self.css_rule.shared_lock().read();
            let block = self
                .position_try_rule
                .borrow()
                .read_with(&guard)
                .block
                .clone();
            CSSPositionTryDescriptors::new(cx, &self.global(), self.upcast(), block)
        })
    }
}
