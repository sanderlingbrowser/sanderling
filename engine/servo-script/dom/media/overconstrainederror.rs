/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;

use crate::dom::bindings::codegen::Bindings::OverconstrainedErrorBinding::OverconstrainedErrorMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::domexception::DOMException;
use crate::dom::globalscope::GlobalScope;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct OverconstrainedError {
    exception: DOMException,
    constraint: String,
}

impl OverconstrainedError {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        constraint: &str,
        message: &str,
    ) -> DomRoot<OverconstrainedError> {
        Self::new_with_proto(cx, global, None, constraint.to_owned(), message.into())
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        constraint: String,
        message: DOMString,
    ) -> DomRoot<OverconstrainedError> {
        let name = DOMString::from_static("OverconstrainedError");
        let exception = DOMException::new_inherited(message, name);
        let error = Box::new(OverconstrainedError { exception, constraint });
        reflect_dom_object_with_proto(cx, error, global, proto)
    }
}

impl OverconstrainedErrorMethods<crate::DomTypeHolder> for OverconstrainedError {
    /// <https://w3c.github.io/mediacapture-main/#dom-overconstrainederror-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        constraint: DOMString,
        message: DOMString,
    ) -> DomRoot<OverconstrainedError> {
        Self::new_with_proto(cx, window.as_global_scope(), proto, constraint.to_string(), message)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-overconstrainederror-constraint>
    fn Constraint(&self) -> DOMString {
        self.constraint.as_str().into()
    }
}
