/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::Locked;

use super::cssrule::CSSRule;
use super::cssstyledeclaration::{CSSModificationAccess, CSSStyleDeclaration, CSSStyleOwner};
use crate::dom::GlobalScope;
use crate::dom::bindings::codegen::Bindings::CSSFunctionDescriptorsBinding::CSSFunctionDescriptorsMethods;
use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;

/// Added for Sanderling: the declarations in a `@function` rule.
#[dom_struct]
pub(crate) struct CSSFunctionDescriptors {
    style_declaration: CSSStyleDeclaration,
}

impl CSSFunctionDescriptors {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        rule: &CSSRule,
        block: Arc<Locked<PropertyDeclarationBlock>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                style_declaration: CSSStyleDeclaration::new_inherited(
                    CSSStyleOwner::CSSRule(Dom::from_ref(rule), RefCell::new(block)),
                    None,
                    CSSModificationAccess::ReadWrite,
                ),
            }),
            global,
        )
    }
}

impl CSSFunctionDescriptorsMethods<crate::DomTypeHolder> for CSSFunctionDescriptors {
    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctiondescriptors-result>
    fn Result(&self, no_gc: &NoGC) -> DOMString {
        self.style_declaration
            .GetPropertyValue(no_gc, DOMString::from("result"))
    }

    /// <https://drafts.csswg.org/css-mixins-1/#dom-cssfunctiondescriptors-result>
    fn SetResult(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
        self.style_declaration.SetProperty(
            cx,
            DOMString::from("result"),
            value,
            DOMString::new(),
        )
    }

    fn IndexedGetter(&self, index: u32) -> Option<DOMString> {
        self.style_declaration.declared_property(index)
    }

    fn Length(&self, _cx: &JSContext) -> u32 {
        self.style_declaration.declared_properties()
    }
}
