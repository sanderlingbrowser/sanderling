/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::shared_lock::{Locked, SharedRwLockReadGuard, ToCssWithGuard};
use style::stylesheets::{CssRuleType, NestedDeclarationsRule};

use super::cssfunctiondescriptors::CSSFunctionDescriptors;
use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstyledeclaration::CSSStyleDeclaration;
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSFunctionDeclarationsBinding::CSSFunctionDeclarationsMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

/// Added for Sanderling: declarations in a `@function` rule.
#[dom_struct]
pub(crate) struct CSSFunctionDeclarations {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    nesteddeclarationsrule: RefCell<Arc<Locked<NestedDeclarationsRule>>>,
    style_declaration: MutNullableDom<CSSFunctionDescriptors>,
}

impl CSSFunctionDeclarations {
    pub(crate) fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        nesteddeclarationsrule: Arc<Locked<NestedDeclarationsRule>>,
    ) -> Self {
        Self {
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            nesteddeclarationsrule: RefCell::new(nesteddeclarationsrule),
            style_declaration: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        nesteddeclarationsrule: Arc<Locked<NestedDeclarationsRule>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(
                parent_rule,
                parent_stylesheet,
                nesteddeclarationsrule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(
        &self,
        nesteddeclarationsrule: Arc<Locked<NestedDeclarationsRule>>,
        guard: &SharedRwLockReadGuard,
    ) {
        if let Some(ref style_decl) = self.style_declaration.get() {
            style_decl
                .upcast::<CSSStyleDeclaration>()
                .update_property_declaration_block(&nesteddeclarationsrule.read_with(guard).block);
        }
        *self.nesteddeclarationsrule.borrow_mut() = nesteddeclarationsrule;
    }
}

impl SpecificCSSRule for CSSFunctionDeclarations {
    fn ty(&self) -> CssRuleType {
        CssRuleType::NestedDeclarations
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.nesteddeclarationsrule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }
}

impl CSSFunctionDeclarationsMethods<crate::DomTypeHolder> for CSSFunctionDeclarations {
    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctiondeclarations-style>
    fn Style(&self, cx: &mut JSContext) -> DomRoot<CSSFunctionDescriptors> {
        self.style_declaration.or_init(|| {
            let guard = self.css_rule.shared_lock().read();
            let block = self
                .nesteddeclarationsrule
                .borrow()
                .read_with(&guard)
                .block
                .clone();
            drop(guard);
            CSSFunctionDescriptors::new(cx, &self.global(), self.upcast(), block)
        })
    }
}
