/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::ExternalBinding::ExternalMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::window::Window;

/// `window.external`, which does nothing. Old scripts look for browsers by what is in it.
/// <https://html.spec.whatwg.org/multipage/#external>
#[dom_struct]
pub(crate) struct External {
    reflector_: Reflector,
}

impl External {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<External> {
        let external = External {
            reflector_: Reflector::new(),
        };
        reflect_dom_object(cx, Box::new(external), window)
    }
}

impl ExternalMethods<crate::DomTypeHolder> for External {
    /// <https://html.spec.whatwg.org/multipage/#dom-external-addsearchprovider>
    fn AddSearchProvider(&self) {}

    /// <https://html.spec.whatwg.org/multipage/#dom-external-issearchproviderinstalled>
    fn IsSearchProviderInstalled(&self) {}
}
