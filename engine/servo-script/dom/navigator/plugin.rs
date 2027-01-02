/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::NavigatorBinding::NavigatorMethods;
use crate::dom::bindings::codegen::Bindings::PluginBinding::PluginMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::mimetype::{MIME_TYPES, MimeType};

/// <https://html.spec.whatwg.org/multipage/#pdf-viewer-plugin-objects>
///
/// Every browser that shows PDF files says that it has these, whatever it has in fact.
pub(crate) const PLUGINS: [&str; 5] = [
    "PDF Viewer",
    "Chrome PDF Viewer",
    "Chromium PDF Viewer",
    "Microsoft Edge PDF Viewer",
    "WebKit built-in PDF",
];

#[dom_struct]
pub(crate) struct Plugin {
    reflector_: Reflector,
    name: &'static str,
}

impl Plugin {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        name: &'static str,
    ) -> DomRoot<Plugin> {
        reflect_dom_object(
            cx,
            Box::new(Plugin {
                reflector_: Reflector::new(),
                name,
            }),
            global,
        )
    }
}

impl PluginMethods<crate::DomTypeHolder> for Plugin {
    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-name>
    fn Name(&self) -> DOMString {
        self.name.into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-description>
    fn Description(&self) -> DOMString {
        "Portable Document Format".into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-filename>
    fn Filename(&self) -> DOMString {
        "internal-pdf-viewer".into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-length>
    fn Length(&self) -> u32 {
        MIME_TYPES.len() as u32
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-item>
    fn Item(&self, cx: &mut JSContext, index: u32) -> Option<DomRoot<MimeType>> {
        let navigator = self.global().as_window().Navigator(cx);
        navigator.MimeTypes(cx).item(index as usize)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-nameditem>
    fn NamedItem(&self, cx: &mut JSContext, name: DOMString) -> Option<DomRoot<MimeType>> {
        let index = MIME_TYPES.iter().position(|mime_type| name == *mime_type)?;
        self.Item(cx, index as u32)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-plugin-item>
    fn IndexedGetter(&self, cx: &mut JSContext, index: u32) -> Option<DomRoot<MimeType>> {
        self.Item(cx, index)
    }

    // check-tidy: no specs after this line
    fn NamedGetter(&self, cx: &mut JSContext, name: DOMString) -> Option<DomRoot<MimeType>> {
        self.NamedItem(cx, name)
    }

    /// <https://heycam.github.io/webidl/#dfn-supported-property-names>
    fn SupportedPropertyNames(&self, _: &NoGC) -> Vec<DOMString> {
        MIME_TYPES.iter().map(|name| (*name).into()).collect()
    }
}
