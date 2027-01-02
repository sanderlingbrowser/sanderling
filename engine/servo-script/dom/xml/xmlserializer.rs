/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};

use crate::dom::bindings::codegen::Bindings::XMLSerializerBinding::XMLSerializerMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::node::Node;
use crate::dom::window::Window;
use crate::dom::xml::serialization::serialize_as_xml;

#[dom_struct]
pub(crate) struct XMLSerializer {
    reflector_: Reflector,
    window: Dom<Window>,
}

impl XMLSerializer {
    fn new_inherited(window: &Window) -> XMLSerializer {
        XMLSerializer {
            reflector_: Reflector::new(),
            window: Dom::from_ref(window),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<XMLSerializer> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(XMLSerializer::new_inherited(window)),
            window,
            proto,
        )
    }
}

impl XMLSerializerMethods<crate::DomTypeHolder> for XMLSerializer {
    /// <https://w3c.github.io/DOM-Parsing/#dom-xmlserializer>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<XMLSerializer>> {
        Ok(XMLSerializer::new(cx, window, proto))
    }

    /// <https://w3c.github.io/DOM-Parsing/#the-xmlserializer-interface>
    fn SerializeToString(&self, cx: &mut JSContext, root: &Node) -> Fallible<DOMString> {
        serialize_as_xml(cx, root, false, false)
    }
}
