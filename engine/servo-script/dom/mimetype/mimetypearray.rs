/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::MimeTypeArrayBinding::MimeTypeArrayMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::mimetype::{MIME_TYPES, MimeType};

#[dom_struct]
pub(crate) struct MimeTypeArray {
    reflector_: Reflector,
    items: Vec<Dom<MimeType>>,
}

impl MimeTypeArray {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<MimeTypeArray> {
        rooted_vec!(let mut items);
        for name in MIME_TYPES {
            items.push(Dom::from_ref(&*MimeType::new(cx, global, name)));
        }
        let array = MimeTypeArray {
            reflector_: Reflector::new(),
            items: items.iter().map(|item| Dom::from_ref(&**item)).collect(),
        };
        reflect_dom_object(cx, Box::new(array), global)
    }

    pub(crate) fn item(&self, index: usize) -> Option<DomRoot<MimeType>> {
        self.items.get(index).map(|item| item.as_rooted())
    }
}

impl MimeTypeArrayMethods<crate::DomTypeHolder> for MimeTypeArray {
    /// <https://html.spec.whatwg.org/multipage/#dom-mimetypearray-length>
    fn Length(&self) -> u32 {
        self.items.len() as u32
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetypearray-item>
    fn Item(&self, index: u32) -> Option<DomRoot<MimeType>> {
        self.item(index as usize)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetypearray-nameditem>
    fn NamedItem(&self, name: DOMString) -> Option<DomRoot<MimeType>> {
        self.item(MIME_TYPES.iter().position(|known| name == *known)?)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-mimetypearray-item>
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<MimeType>> {
        self.item(index as usize)
    }

    // check-tidy: no specs after this line
    fn NamedGetter(&self, name: DOMString) -> Option<DomRoot<MimeType>> {
        self.item(MIME_TYPES.iter().position(|known| name == *known)?)
    }

    /// <https://heycam.github.io/webidl/#dfn-supported-property-names>
    fn SupportedPropertyNames(&self, _: &NoGC) -> Vec<DOMString> {
        MIME_TYPES.iter().map(|name| (*name).into()).collect()
    }
}
