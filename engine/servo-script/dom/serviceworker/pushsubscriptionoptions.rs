/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::typedarray::HeapArrayBuffer;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::trace::RootedTraceableBox;

use crate::dom::authenticatorresponse::Bytes;
use crate::dom::bindings::codegen::Bindings::PushSubscriptionOptionsBinding::PushSubscriptionOptionsMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;

/// Added for Sanderling: <https://w3c.github.io/push-api/#pushsubscriptionoptions-interface>
#[dom_struct]
pub(crate) struct PushSubscriptionOptions {
    reflector_: Reflector,
    server_key: Bytes,
}

impl PushSubscriptionOptions {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        server_key: Vec<u8>,
    ) -> DomRoot<PushSubscriptionOptions> {
        let options = PushSubscriptionOptions {
            reflector_: Reflector::new(),
            server_key: Bytes::new(server_key),
        };
        reflect_dom_object(cx, Box::new(options), global)
    }
}

impl PushSubscriptionOptionsMethods<crate::DomTypeHolder> for PushSubscriptionOptions {
    /// <https://w3c.github.io/push-api/#dom-pushsubscriptionoptions-uservisibleonly>
    fn UserVisibleOnly(&self) -> bool {
        true
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscriptionoptions-applicationserverkey>
    fn GetApplicationServerKey(
        &self,
        cx: &mut JSContext,
    ) -> Option<RootedTraceableBox<HeapArrayBuffer>> {
        Some(self.server_key.buffer(cx))
    }
}
