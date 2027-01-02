/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::JSObject;
use js::rust::{CustomAutoRooterGuard, HandleValue};
use script_bindings::reflector::reflect_dom_object;
use servo_base::id::ServiceWorkerId;
use servo_constellation_traits::service_workers::{
    ServiceWorkerInfo, ServiceWorkerMessage, ServiceWorkerState as BrowserServiceWorkerState,
};
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::MessagePortBinding::StructuredSerializeOptions;
use crate::dom::bindings::codegen::Bindings::ServiceWorkerBinding::{
    ServiceWorkerMethods, ServiceWorkerState,
};
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::USVString;
use crate::dom::bindings::structuredclone;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;

/// What scripts see of a service worker. [`GlobalScope::service_worker`] makes sure that there is
/// only one for each worker.
#[dom_struct]
pub(crate) struct ServiceWorker {
    eventtarget: EventTarget,
    #[no_trace]
    script_url: ServoUrl,
    state: Cell<ServiceWorkerState>,
    #[no_trace]
    worker_id: ServiceWorkerId,
}

impl ServiceWorker {
    fn new_inherited(info: &ServiceWorkerInfo) -> ServiceWorker {
        ServiceWorker {
            eventtarget: EventTarget::new_inherited(),
            script_url: info.script_url.clone(),
            state: Cell::new(to_script_state(info.state)),
            worker_id: info.id,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        info: &ServiceWorkerInfo,
    ) -> DomRoot<ServiceWorker> {
        reflect_dom_object(cx, Box::new(ServiceWorker::new_inherited(info)), global)
    }

    pub(crate) fn set_state(&self, state: BrowserServiceWorkerState) {
        self.state.set(to_script_state(state));
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworker-postmessage-message-options>
    fn post_message_impl(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        // Step 4. Let serializeWithTransferResult be StructuredSerializeWithTransfer(message,
        // options["transfer"]). Rethrow any exceptions.
        // A redundant worker is no reason for an exception any longer.
        let data = structuredclone::write(cx, message, Some(transfer))?;
        // Step 5 and 6. The browser starts the worker if it does not run, and adds who has sent it.
        self.global()
            .send_to_service_workers(ServiceWorkerMessage::PostToWorker(
                self.worker_id,
                Box::new(data),
            ));
        Ok(())
    }
}

fn to_script_state(state: BrowserServiceWorkerState) -> ServiceWorkerState {
    match state {
        BrowserServiceWorkerState::Parsed | BrowserServiceWorkerState::Installing => {
            ServiceWorkerState::Installing
        },
        BrowserServiceWorkerState::Installed => ServiceWorkerState::Installed,
        BrowserServiceWorkerState::Activating => ServiceWorkerState::Activating,
        BrowserServiceWorkerState::Activated => ServiceWorkerState::Activated,
        BrowserServiceWorkerState::Redundant => ServiceWorkerState::Redundant,
    }
}

impl ServiceWorkerMethods<crate::DomTypeHolder> for ServiceWorker {
    /// <https://w3c.github.io/ServiceWorker/#service-worker-state-attribute>
    fn State(&self) -> ServiceWorkerState {
        self.state.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-url-attribute>
    fn ScriptURL(&self) -> USVString {
        USVString(self.script_url.as_str().to_owned())
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-postmessage>
    fn PostMessage(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        self.post_message_impl(cx, message, transfer)
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-postmessage>
    fn PostMessage_(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        options: &StructuredSerializeOptions,
    ) -> ErrorResult {
        auto_root!(&in(cx) let guard =
            options
                .transfer
                .iter()
                .map(|js| js.get())
                .collect::<Vec<_>>());
        self.post_message_impl(cx, message, guard)
    }

    // https://w3c.github.io/ServiceWorker/#service-worker-container-onerror-attribute
    event_handler!(error, GetOnerror, SetOnerror);

    // https://w3c.github.io/ServiceWorker/#ref-for-service-worker-onstatechange-attribute-1
    event_handler!(statechange, GetOnstatechange, SetOnstatechange);
}
