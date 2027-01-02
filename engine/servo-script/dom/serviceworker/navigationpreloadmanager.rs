/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use net_traits::trim_http_whitespace;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_constellation_traits::service_workers::ServiceWorkerMessage;

use crate::dom::bindings::codegen::Bindings::NavigationPreloadManagerBinding::NavigationPreloadManagerMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::ByteString;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::serviceworkerregistration::ServiceWorkerRegistration;

#[dom_struct]
pub(crate) struct NavigationPreloadManager {
    reflector_: Reflector,
    serviceworker_registration: Dom<ServiceWorkerRegistration>,
}

impl NavigationPreloadManager {
    fn new_inherited(registration: &ServiceWorkerRegistration) -> NavigationPreloadManager {
        NavigationPreloadManager {
            reflector_: Reflector::new(),
            serviceworker_registration: Dom::from_ref(registration),
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        registration: &ServiceWorkerRegistration,
    ) -> DomRoot<NavigationPreloadManager> {
        let manager = NavigationPreloadManager::new_inherited(registration);
        reflect_dom_object(cx, Box::new(manager), global)
    }

    /// Changes what is given. The browser has the state, as all pages and workers share it.
    fn change(
        &self,
        cx: &mut CurrentRealm,
        is_enabled: Option<bool>,
        header: Option<Vec<u8>>,
    ) -> RootedPromise {
        // If registration’s active worker is null, then reject promise with an "InvalidStateError"
        // DOMException.
        if !self.serviceworker_registration.is_active() {
            let promise = Promise::new_in_realm(cx);
            promise.reject_error(
                cx,
                Error::InvalidState(Some("Registration has no active worker".into())),
            );
            return promise;
        }
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::SetPreload {
                    number,
                    registration: self.serviceworker_registration.registration_id(),
                    is_enabled,
                    header,
                }
            })
    }
}

impl NavigationPreloadManagerMethods<crate::DomTypeHolder> for NavigationPreloadManager {
    /// <https://w3c.github.io/ServiceWorker/#navigation-preload-manager-enable>
    fn Enable(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.change(cx, Some(true), None)
    }

    /// <https://w3c.github.io/ServiceWorker/#navigation-preload-manager-disable>
    fn Disable(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.change(cx, Some(false), None)
    }

    /// <https://w3c.github.io/ServiceWorker/#navigation-preload-manager-setheadervalue>
    fn SetHeaderValue(&self, cx: &mut CurrentRealm, value: ByteString) -> RootedPromise {
        // Step 1. Let value be the result of normalizing value.
        let value = Vec::<u8>::from(value);
        let value = trim_http_whitespace(&value);

        // Step 2. If value is not a header value, return a promise rejected with a TypeError.
        if value
            .iter()
            .any(|byte| matches!(byte, b'\0' | b'\r' | b'\n'))
        {
            let promise = Promise::new_in_realm(cx);
            promise.reject_error(cx, Error::Type(c"Invalid header value".to_owned()));
            return promise;
        }
        self.change(cx, None, Some(value.to_vec()))
    }

    /// <https://w3c.github.io/ServiceWorker/#navigation-preload-manager-getstate>
    fn GetState(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::GetPreload(
                    number,
                    self.serviceworker_registration.registration_id(),
                )
            })
    }
}
