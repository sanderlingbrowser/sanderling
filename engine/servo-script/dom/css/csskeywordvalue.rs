/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

use crate::dom::bindings::codegen::Bindings::CSSKeywordValueBinding::CSSKeywordValueMethods;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::globalscope::GlobalScope;

/// <https://drafts.css-houdini.org/css-typed-om-1/#csskeywordvalue>
#[dom_struct]
pub(crate) struct CSSKeywordValue {
    style_value: CSSStyleValue,
    value: DomRefCell<String>,
}

impl CSSKeywordValue {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        value: String,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                style_value: CSSStyleValue::new_inherited(String::new()),
                value: DomRefCell::new(value),
            }),
            global,
            proto,
        )
    }

    pub(crate) fn value(&self) -> String {
        self.value.borrow().clone()
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        let _ = cssparser::serialize_identifier(&self.value.borrow(), &mut text);
        text
    }
}

impl CSSKeywordValueMethods<crate::DomTypeHolder> for CSSKeywordValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csskeywordvalue-csskeywordvalue>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        value: USVString,
    ) -> Fallible<DomRoot<Self>> {
        if value.0.is_empty() {
            return Err(Error::Type(c"A keyword cannot be empty".to_owned()));
        }
        Ok(Self::new(cx, global, proto, value.0))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csskeywordvalue-value>
    fn Value(&self) -> USVString {
        USVString(self.value.borrow().clone())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csskeywordvalue-value>
    fn SetValue(&self, value: USVString) -> ErrorResult {
        if value.0.is_empty() {
            return Err(Error::Type(c"A keyword cannot be empty".to_owned()));
        }
        *self.value.borrow_mut() = value.0;
        Ok(())
    }
}
