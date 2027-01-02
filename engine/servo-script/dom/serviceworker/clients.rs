/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_constellation_traits::service_workers::{
    FromServiceWorker, ServiceWorkerClientType, ServiceWorkerMessage,
};

use crate::dom::bindings::codegen::Bindings::ClientsBinding::{
    ClientQueryOptions, ClientType, ClientsMethods,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};

/// <https://w3c.github.io/ServiceWorker/#clients-interface>
#[dom_struct]
pub(crate) struct Clients {
    reflector_: Reflector,
}

impl Clients {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Clients> {
        reflect_dom_object(
            cx,
            Box::new(Clients {
                reflector_: Reflector::new(),
            }),
            global,
        )
    }
}

impl ClientsMethods<crate::DomTypeHolder> for Clients {
    /// <https://w3c.github.io/ServiceWorker/#dom-clients-get>
    fn Get(&self, cx: &mut JSContext, id: DOMString) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::FromWorker(FromServiceWorker::GetClient(
                    number,
                    id.to_string(),
                ))
            })
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-matchall>
    fn MatchAll(&self, cx: &mut JSContext, options: &ClientQueryOptions) -> RootedPromise {
        let kind = match options.type_ {
            ClientType::Window => ServiceWorkerClientType::Window,
            ClientType::Worker => ServiceWorkerClientType::Worker,
            ClientType::Sharedworker => ServiceWorkerClientType::SharedWorker,
            ClientType::All => ServiceWorkerClientType::All,
        };
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::FromWorker(FromServiceWorker::MatchClients {
                    number,
                    include_uncontrolled: options.includeUncontrolled,
                    kind,
                })
            })
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-openwindow>
    fn OpenWindow(&self, cx: &mut JSContext, url: USVString) -> RootedPromise {
        let global = self.global();
        // Step 1. Let url be the result of parsing url with this's relevant settings object's API
        // base URL.
        // Step 2. If url is failure, return a promise rejected with a TypeError.
        // Step 3. If url is about:blank, return a promise rejected with a TypeError.
        let url = match global.api_base_url().join(&url.0) {
            Ok(url) if url.as_str() != "about:blank" => url,
            _ => {
                let promise = Promise::new(cx, &global);
                promise.reject_error(cx, Error::Type(c"Invalid URL".to_owned()));
                return promise;
            },
        };
        // Step 4. If this's relevant global object is not triggered by user activation, return a
        // promise rejected with an "InvalidAccessError" DOMException.
        // The browser knows whether the user has clicked on a notification.
        global.ask_service_workers(cx, EmptyAnswer::Null, |number| {
            ServiceWorkerMessage::FromWorker(FromServiceWorker::OpenWindow(number, url))
        })
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-claim>
    fn Claim(&self, cx: &mut JSContext) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::FromWorker(FromServiceWorker::Claim(number))
            })
    }
}
