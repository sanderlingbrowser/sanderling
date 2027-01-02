/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::MimeTypeBinding::MimeTypeMethods;
use crate::dom::bindings::codegen::Bindings::NavigatorBinding::NavigatorMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::plugin::Plugin;

/// <https://html.spec.whatwg.org/multipage/#pdf-viewer-mime-type-objects>
pub(crate) const MIME_TYPES: [&str; 2] = ["application/pdf", "text/pdf"];

#[dom_struct]
pub(crate) struct MimeType {
    reflector_: Reflector,
    name: &'static str,
}

impl MimeType {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        name: &'static str,
    ) -> DomRoot<MimeType> {
        reflect_dom_object(
            cx,
            Box::new(MimeType {
                reflector_: Reflector::new(),
                name,
            }),
            global,
        )
    }
}

impl MimeTypeMethods<crate::DomTypeHolder> for MimeType {
    /// <https://html.spec.whatwg.org/multipage/#dom-mimetype-type>
    fn Type(&self) -> DOMString {
        self.name.into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetype-description>
    fn Description(&self) -> DOMString {
        "Portable Document Format".into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetype-suffixes>
    fn Suffixes(&self) -> DOMString {
        "pdf".into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetype-enabledplugin>
    fn EnabledPlugin(&self, cx: &mut JSContext) -> DomRoot<Plugin> {
        let navigator = self.global().as_window().Navigator(cx);
        let plugins = navigator.Plugins(cx);
        plugins.item(0).expect("There are always some")
    }
}
