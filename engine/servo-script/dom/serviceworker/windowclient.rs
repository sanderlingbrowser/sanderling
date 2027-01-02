/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::root::DomRoot;
use servo_constellation_traits::service_workers::{
    FromServiceWorker, ServiceWorkerClientInfo, ServiceWorkerMessage,
};

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentVisibilityState;
use crate::dom::bindings::codegen::Bindings::WindowClientBinding::WindowClientMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::USVString;
use crate::dom::client::Client;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};

#[dom_struct]
pub(crate) struct WindowClient {
    client: Client,
}

impl WindowClient {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        info: ServiceWorkerClientInfo,
    ) -> DomRoot<WindowClient> {
        reflect_dom_object(
            cx,
            Box::new(WindowClient {
                client: Client::new_inherited(info),
            }),
            global,
        )
    }
}

impl WindowClientMethods<crate::DomTypeHolder> for WindowClient {
    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-visibilitystate>
    fn VisibilityState(&self) -> DocumentVisibilityState {
        if self.client.info().is_visible {
            DocumentVisibilityState::Visible
        } else {
            DocumentVisibilityState::Hidden
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-focused>
    fn Focused(&self) -> bool {
        self.client.info().is_focused
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-focus>
    fn Focus(&self, cx: &mut JSContext) -> RootedPromise {
        // The browser knows whether the user has done something that allows it.
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Null, |number| {
                ServiceWorkerMessage::FromWorker(FromServiceWorker::Focus(
                    number,
                    self.client.info().id.clone(),
                ))
            })
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-navigate>
    fn Navigate(&self, cx: &mut JSContext, url: USVString) -> RootedPromise {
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
        global.ask_service_workers(cx, EmptyAnswer::Null, |number| {
            ServiceWorkerMessage::FromWorker(FromServiceWorker::Navigate(
                number,
                self.client.info().id.clone(),
                url,
            ))
        })
    }
}
