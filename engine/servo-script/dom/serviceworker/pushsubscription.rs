/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use embedder_traits::{PushAct, PushSubscriptionInfo};
use js::context::JSContext;
use js::typedarray::HeapArrayBuffer;
use script_bindings::record::Record;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::trace::RootedTraceableBox;
use servo_base::id::ServiceWorkerRegistrationId;
use servo_constellation_traits::service_workers::ServiceWorkerMessage;

use crate::dom::authenticatorresponse::Bytes;
use crate::dom::bindings::codegen::Bindings::PushSubscriptionBinding::{
    PushEncryptionKeyName, PushSubscriptionJSON, PushSubscriptionMethods,
};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::RootedPromise;
use crate::dom::pushsubscriptionoptions::PushSubscriptionOptions;

/// Added for Sanderling: <https://w3c.github.io/push-api/#pushsubscription-interface>
#[dom_struct]
pub(crate) struct PushSubscription {
    reflector_: Reflector,
    #[no_trace]
    registration: ServiceWorkerRegistrationId,
    #[no_trace]
    info: PushSubscriptionInfo,
    options: Dom<PushSubscriptionOptions>,
}

impl PushSubscription {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        registration: ServiceWorkerRegistrationId,
        info: PushSubscriptionInfo,
    ) -> DomRoot<PushSubscription> {
        let options = PushSubscriptionOptions::new(cx, global, info.server_key.clone());
        let subscription = PushSubscription {
            reflector_: Reflector::new(),
            registration,
            info,
            options: Dom::from_ref(&*options),
        };
        reflect_dom_object(cx, Box::new(subscription), global)
    }
}

impl PushSubscriptionMethods<crate::DomTypeHolder> for PushSubscription {
    /// <https://w3c.github.io/push-api/#dom-pushsubscription-endpoint>
    fn Endpoint(&self) -> USVString {
        USVString(self.info.endpoint.clone())
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscription-expirationtime>
    fn GetExpirationTime(&self) -> Option<u64> {
        None
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscription-options>
    fn Options(&self) -> DomRoot<PushSubscriptionOptions> {
        DomRoot::from_ref(&*self.options)
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscription-getkey>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn GetKey(
        &self,
        cx: &mut JSContext,
        name: PushEncryptionKeyName,
    ) -> Option<RootedTraceableBox<HeapArrayBuffer>> {
        let key = match name {
            PushEncryptionKeyName::P256dh => &self.info.public_key,
            PushEncryptionKeyName::Auth => &self.info.secret,
        };
        Some(Bytes::new(key.clone()).buffer(cx))
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscription-unsubscribe>
    fn Unsubscribe(&self, cx: &mut JSContext) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Boolean, |number| {
                ServiceWorkerMessage::Push(number, self.registration, PushAct::Unsubscribe)
            })
    }

    /// <https://w3c.github.io/push-api/#dom-pushsubscription-tojson>
    fn ToJSON(&self) -> PushSubscriptionJSON {
        let mut keys = Record::new();
        for (name, key) in [("p256dh", &self.info.public_key), ("auth", &self.info.secret)] {
            let key = sanderling_passkeys::base64url(key);
            keys.insert(DOMString::from(name), USVString(key));
        }
        PushSubscriptionJSON {
            endpoint: Some(self.Endpoint()),
            expirationTime: None,
            keys: Some(keys),
        }
    }
}
