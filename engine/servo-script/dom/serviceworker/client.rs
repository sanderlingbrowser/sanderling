/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::JSObject;
use js::rust::{CustomAutoRooterGuard, HandleValue};
use script_bindings::error::ErrorResult;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_constellation_traits::service_workers::{
    FromServiceWorker, ServiceWorkerClientInfo, ServiceWorkerClientType, ServiceWorkerFrameType,
    ServiceWorkerMessage,
};

use crate::dom::bindings::codegen::Bindings::ClientBinding::{ClientMethods, FrameType};
use crate::dom::bindings::codegen::Bindings::ClientsBinding::ClientType;
use crate::dom::bindings::codegen::Bindings::MessagePortBinding::StructuredSerializeOptions;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::globalscope::GlobalScope;
use crate::dom::windowclient::WindowClient;

/// What a service worker knew of a page when it asked for it.
#[dom_struct]
pub(crate) struct Client {
    reflector_: Reflector,
    #[no_trace]
    info: ServiceWorkerClientInfo,
}

impl Client {
    pub(crate) fn new_inherited(info: ServiceWorkerClientInfo) -> Client {
        Client {
            reflector_: Reflector::new(),
            info,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#create-client-algorithm> and
    /// <https://w3c.github.io/ServiceWorker/#create-window-client-algorithm>
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        info: ServiceWorkerClientInfo,
    ) -> DomRoot<Client> {
        if info.kind == ServiceWorkerClientType::Window {
            return DomRoot::upcast(WindowClient::new(cx, global, info));
        }
        reflect_dom_object(cx, Box::new(Client::new_inherited(info)), global)
    }

    pub(crate) fn info(&self) -> &ServiceWorkerClientInfo {
        &self.info
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
    fn post_message_impl(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        // Step 3. Let serializeWithTransferResult be StructuredSerializeWithTransfer(message,
        // options["transfer"]). Rethrow any exceptions.
        let data = structuredclone::write(cx, message, Some(transfer))?;
        // Step 4. The browser finds the client, and the page fires the event.
        self.global()
            .send_to_service_workers(ServiceWorkerMessage::FromWorker(
                FromServiceWorker::PostToClient(self.info.id.clone(), Box::new(data)),
            ));
        Ok(())
    }
}

impl ClientMethods<crate::DomTypeHolder> for Client {
    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage>
    fn PostMessage(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        self.post_message_impl(cx, message, transfer)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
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

    /// <https://w3c.github.io/ServiceWorker/#client-url>
    fn Url(&self) -> USVString {
        USVString(self.info.url.as_str().to_owned())
    }

    /// <https://w3c.github.io/ServiceWorker/#client-frametype>
    fn FrameType(&self) -> FrameType {
        match self.info.frame_type {
            ServiceWorkerFrameType::Auxiliary => FrameType::Auxiliary,
            ServiceWorkerFrameType::TopLevel => FrameType::Top_level,
            ServiceWorkerFrameType::Nested => FrameType::Nested,
            ServiceWorkerFrameType::None => FrameType::None,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#client-id>
    fn Id(&self) -> DOMString {
        self.info.id.as_str().into()
    }

    /// <https://w3c.github.io/ServiceWorker/#client-type>
    fn Type(&self) -> ClientType {
        match self.info.kind {
            ServiceWorkerClientType::Window => ClientType::Window,
            ServiceWorkerClientType::Worker => ClientType::Worker,
            ServiceWorkerClientType::SharedWorker => ClientType::Sharedworker,
            ServiceWorkerClientType::All => ClientType::All,
        }
    }
}
