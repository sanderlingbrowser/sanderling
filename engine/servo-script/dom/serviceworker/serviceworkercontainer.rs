/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use content_security_policy as csp;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::{NullValue, UndefinedValue};
use js::realm::CurrentRealm;
use net_traits::request::Destination;
use script_bindings::callback::RootedCallback;
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object;
use servo_base::generic_channel::{self, GenericCallback};
use servo_constellation_traits::StructuredSerializedData;
use servo_constellation_traits::service_workers::{
    ServiceWorkerInfo, ServiceWorkerMessage, ServiceWorkerType, UpdateViaCache,
};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::dom::bindings::codegen::Bindings::EventHandlerBinding::EventHandlerNonNull;
use crate::dom::bindings::codegen::Bindings::ServiceWorkerContainerBinding::{
    RegistrationOptions, ServiceWorkerContainerMethods,
};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerRegistrationBinding::ServiceWorkerUpdateViaCache;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::Bindings::WorkerBinding::WorkerType;
use crate::dom::bindings::codegen::UnionTypes::{
    TrustedScriptURLOrUSVString, WindowProxyOrMessagePortOrServiceWorker,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::csp::GlobalCspReporting;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::messageevent::MessageEvent;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::trustedtypes::trustedscripturl::TrustedScriptURL;
use crate::dom::window::Window;

/// What a worker has sent with `Client.postMessage()`.
struct ClientMessage {
    source: ServiceWorkerInfo,
    origin: ImmutableOrigin,
    data: Box<StructuredSerializedData>,
}

/// <https://w3c.github.io/ServiceWorker/#serviceworkercontainer>
#[dom_struct]
pub(crate) struct ServiceWorkerContainer {
    eventtarget: EventTarget,

    /// <https://w3c.github.io/ServiceWorker/#dfn-service-worker-client-active-service-worker>
    controller: MutNullableDom<ServiceWorker>,

    /// <https://w3c.github.io/ServiceWorker/#serviceworkercontainer-ready-promise>
    ready: DomRefCell<Option<TracedPromise>>,

    /// <https://w3c.github.io/ServiceWorker/#dfn-client-message-queue>, until it is enabled.
    #[ignore_malloc_size_of = "Only there while the page loads"]
    #[no_trace]
    waiting_messages: RefCell<VecDeque<ClientMessage>>,

    are_messages_enabled: Cell<bool>,
}

impl ServiceWorkerContainer {
    fn new_inherited() -> ServiceWorkerContainer {
        ServiceWorkerContainer {
            eventtarget: EventTarget::new_inherited(),
            controller: Default::default(),
            ready: Default::default(),
            waiting_messages: Default::default(),
            are_messages_enabled: Default::default(),
        }
    }

    /// Also tells the browser that this page wants to hear about service workers. Pages that do
    /// not use them do not get here.
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<ServiceWorkerContainer> {
        let global = window.upcast::<GlobalScope>();
        let container = reflect_dom_object(
            cx,
            Box::new(ServiceWorkerContainer::new_inherited()),
            global,
        );
        let is_loaded = window
            .Document()
            .navigation_timing()
            .dom_content_loaded_event_end
            .get()
            .is_some();
        container.are_messages_enabled.set(is_loaded);
        container.connect(cx, global);
        container
    }

    fn connect(&self, cx: &mut JSContext, global: &GlobalScope) {
        let trusted_global = Trusted::new(global);
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let callback = GenericCallback::new(move |event| {
            let Ok(event) = event else {
                return error!("Could not read an event about service workers");
            };
            let trusted_global = trusted_global.clone();
            task_source.queue(task!(service_worker_event: move |cx| {
                trusted_global.root().handle_service_worker_event(cx, event);
            }));
        });
        let (Ok(callback), Some((sender, receiver))) = (callback, generic_channel::channel())
        else {
            return error!("Could not make a channel for service workers");
        };
        if !global.send_to_service_workers(ServiceWorkerMessage::Connect(callback, sender)) {
            return;
        }
        // The page may read `controller` right now.
        if let Ok(Some(info)) = receiver.recv() {
            let worker = global.service_worker(cx, &info);
            self.controller.set(Some(&worker));
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#notify-controller-change-algorithm>
    pub(crate) fn set_controller(&self, cx: &mut JSContext, info: Option<ServiceWorkerInfo>) {
        let worker = info.map(|info| self.global().service_worker(cx, &info));
        self.controller.set(worker.as_deref());
        self.upcast::<EventTarget>()
            .fire_event(cx, atom!("controllerchange"));
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>, from step
    /// 4.5 on.
    pub(crate) fn receive_message(
        &self,
        cx: &mut JSContext,
        source: ServiceWorkerInfo,
        origin: ImmutableOrigin,
        data: Box<StructuredSerializedData>,
    ) {
        let message = ClientMessage {
            source,
            origin,
            data,
        };
        if self.are_messages_enabled.get() {
            self.fire_message(cx, message);
        } else {
            self.waiting_messages.borrow_mut().push_back(message);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#dfn-client-message-queue>: enables it.
    pub(crate) fn enable_messages(&self) {
        if self.are_messages_enabled.replace(true) {
            return;
        }
        let messages = std::mem::take(&mut *self.waiting_messages.borrow_mut());
        let global = self.global();
        let task_manager = global.task_manager();
        for message in messages {
            let container = Trusted::new(self);
            task_manager.dom_manipulation_task_source().queue(
                task!(service_worker_client_message: move |cx| {
                    container.root().fire_message(cx, message);
                }),
            );
        }
    }

    fn fire_message(&self, cx: &mut JSContext, message: ClientMessage) {
        let global = self.global();
        // Step 4.5.2: Let source be the result of getting the service worker object that
        // represents contextObject’s relevant global object’s service worker in targetClient.
        let source = global.service_worker(cx, &message.source);
        let source = WindowProxyOrMessagePortOrServiceWorker::ServiceWorker(source);
        let origin = DOMString::from(message.origin.ascii_serialization());

        // Step 4.5.3: Let deserializeRecord be StructuredDeserializeWithTransfer(
        // serializeWithTransferResult, destination’s relevant Realm). If this throws an exception,
        // fire an event named messageerror at destination, using MessageEvent, with its origin and
        // source, and abort these steps.
        rooted!(&in(cx) let mut data = UndefinedValue());
        let (type_, ports) =
            match structuredclone::read_for_event(cx, &global, *message.data, data.handle_mut()) {
                Some(ports) => (atom!("message"), ports),
                None => {
                    data.set(NullValue());
                    (atom!("messageerror"), Vec::new())
                },
            };

        // Step 4.5.6: Fire an event named message at destination, using MessageEvent.
        let event = MessageEvent::new(
            cx,
            &global,
            type_,
            false,
            false,
            data.handle(),
            origin,
            Some(&source),
            DOMString::new(),
            ports,
        );
        event.upcast::<Event>().fire(cx, self.upcast());
    }

    /// The steps of <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-register>,
    /// <https://w3c.github.io/ServiceWorker/#start-register> and
    /// <https://w3c.github.io/ServiceWorker/#register-algorithm> that need nothing but the
    /// addresses. The browser checks these again.
    fn parse_addresses(
        &self,
        script_url: &str,
        scope: Option<&USVString>,
    ) -> Fallible<(ServoUrl, ServoUrl)> {
        let global = self.global();
        let base_url = global.api_base_url();

        // Step 1. If scriptURL is failure, reject promise with a TypeError and abort these steps.
        let mut script_url = base_url
            .join(script_url)
            .map_err(|_| Error::Type(c"Invalid script URL".to_owned()))?;
        // Step 2. Set scriptURL’s fragment to null.
        script_url.set_fragment(None);
        // Step 3 and 4.
        check_address(&script_url)?;

        // Step 5. If scopeURL is null, set scopeURL to the result of parsing the string "./" with
        // scriptURL.
        // Step 6. If scopeURL is failure, reject promise with a TypeError and abort these steps.
        let mut scope = match scope {
            Some(scope) => base_url.join(&scope.0),
            None => script_url.join("./"),
        }
        .map_err(|_| Error::Type(c"Invalid scope URL".to_owned()))?;
        // Step 7. Set scopeURL’s fragment to null.
        scope.set_fragment(None);
        // Step 8 and 9.
        check_address(&scope)?;

        // <https://w3c.github.io/ServiceWorker/#register-algorithm>
        // Step 1. If the result of running potentially trustworthy origin with the origin of job’s
        // script url as the argument is Not Trusted, reject with a "SecurityError" DOMException.
        // Step 2. If job’s script url's origin and job’s referrer's origin are not same origin, too.
        // Step 3. If job’s scope url's origin and job’s referrer's origin are not same origin, too.
        let origin = global.origin();
        for url in [&script_url, &scope] {
            if url.origin() != *origin.immutable() || !url.is_potentially_trustworthy() {
                return Err(Error::Security(Some(
                    "Script and scope must be of the origin of the page, which must be secure"
                        .into(),
                )));
            }
        }
        Ok((script_url, scope))
    }

    /// Whether the page's own policy allows this script as a worker. The browser loads the script
    /// without the page, so this has to happen here.
    fn is_allowed_by_policy(&self, cx: &mut JSContext, script_url: &ServoUrl) -> bool {
        let global = self.global();
        let policy_container = global.policy_container();
        let Some(csp_list) = policy_container.csp_list.as_ref() else {
            return true;
        };
        let request = csp::Request {
            url: script_url.clone().into_url(),
            current_url: script_url.clone().into_url(),
            origin: global.origin().immutable().clone().into_url_origin(),
            redirect_count: 0,
            destination: Destination::ServiceWorker,
            initiator: csp::Initiator::None,
            nonce: String::new(),
            integrity_metadata: String::new(),
            parser_metadata: csp::ParserMetadata::None,
        };
        let mut violations = csp_list.report_violations_for_request(&request);
        let (result, more_violations) = csp_list.should_request_be_blocked(&request);
        violations.extend(more_violations);
        if !violations.is_empty() {
            global.report_csp_violations(cx, violations, None, None);
        }
        result == csp::CheckResult::Allowed
    }
}

/// Steps 3 and 4 of <https://w3c.github.io/ServiceWorker/#start-register>, and 8 and 9.
fn check_address(url: &ServoUrl) -> Fallible<()> {
    if !matches!(url.scheme(), "https" | "http") {
        return Err(Error::Type(c"Only secure origins are allowed".to_owned()));
    }
    let path = url.path().to_ascii_lowercase();
    if path.contains("%2f") || path.contains("%5c") {
        return Err(Error::Type(
            c"The URL contains forbidden characters".to_owned(),
        ));
    }
    Ok(())
}

impl ServiceWorkerContainerMethods<crate::DomTypeHolder> for ServiceWorkerContainer {
    /// <https://w3c.github.io/ServiceWorker/#service-worker-container-controller-attribute>
    fn GetController(&self) -> Option<DomRoot<ServiceWorker>> {
        self.controller.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        if let Some(promise) = self.ready.borrow().as_ref() {
            return promise.root(cx);
        }
        let promise = self
            .global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::WaitUntilReady(number)
            });
        *self.ready.borrow_mut() = Some(promise.to_traced());
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-register>
    fn Register(
        &self,
        cx: &mut CurrentRealm,
        script_url: TrustedScriptURLOrUSVString,
        options: &RegistrationOptions,
    ) -> RootedPromise {
        let global = self.global();
        let addresses = TrustedScriptURL::get_trusted_type_compliant_string(
            cx,
            &global,
            script_url,
            "ServiceWorkerContainer register",
        )
        .and_then(|script_url| self.parse_addresses(&script_url.str(), options.scope.as_ref()))
        .and_then(|addresses| {
            if self.is_allowed_by_policy(cx, &addresses.0) {
                Ok(addresses)
            } else {
                Err(Error::Type(
                    c"The Content-Security-Policy of the page forbids the script".to_owned(),
                ))
            }
        });
        let (script_url, scope) = match addresses {
            Ok(addresses) => addresses,
            Err(error) => {
                let promise = Promise::new_in_realm(cx);
                promise.reject_error(cx, error);
                return promise;
            },
        };
        global.ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
            ServiceWorkerMessage::Register {
                number,
                script_url,
                scope,
                kind: match options.type_ {
                    WorkerType::Classic => ServiceWorkerType::Classic,
                    WorkerType::Module => ServiceWorkerType::Module,
                },
                update_via_cache: match options.updateViaCache {
                    ServiceWorkerUpdateViaCache::Imports => UpdateViaCache::Imports,
                    ServiceWorkerUpdateViaCache::All => UpdateViaCache::All,
                    ServiceWorkerUpdateViaCache::None => UpdateViaCache::None,
                },
            }
        })
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-getRegistration>
    fn GetRegistration(&self, cx: &mut CurrentRealm, client_url: USVString) -> RootedPromise {
        let global = self.global();
        // Step 3: Let clientURL be the result of parsing clientURL with this’s relevant settings
        // object’s API base URL.
        let error = match global.api_base_url().join(&client_url.0) {
            // Step 4: If clientURL is failure, return a promise rejected with a TypeError.
            Err(_) => Error::Type(c"Failed to parse clientURL".to_owned()),
            // Step 6: If the origin of clientURL is not client’s origin, return a promise rejected
            // with a "SecurityError" DOMException.
            Ok(url) if url.origin() != *global.origin().immutable() => Error::Security(None),
            Ok(mut url) => {
                // Step 5: Set clientURL’s fragment to null.
                url.set_fragment(None);
                // Step 8 happens in the browser.
                return global.ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                    ServiceWorkerMessage::Find(number, url)
                });
            },
        };
        let promise = Promise::new_in_realm(cx);
        promise.reject_error(cx, error);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-getRegistrations>
    fn GetRegistrations(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, ServiceWorkerMessage::List)
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-startMessages>
    fn StartMessages(&self) {
        self.enable_messages();
    }

    // <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-oncontrollerchange>
    event_handler!(
        controllerchange,
        GetOncontrollerchange,
        SetOncontrollerchange
    );

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-onmessage>
    fn GetOnmessage(&self, cx: &mut JSContext) -> Option<RootedCallback<EventHandlerNonNull>> {
        self.upcast::<EventTarget>()
            .get_event_handler_common(cx, "message")
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-onmessage>
    fn SetOnmessage(
        &self,
        cx: &mut JSContext,
        listener: Option<RootedCallback<EventHandlerNonNull>>,
    ) {
        self.upcast::<EventTarget>()
            .set_event_handler_common(cx, "message", listener);
        // The first time that this is set, the client message queue is enabled.
        self.enable_messages();
    }

    // <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-onmessageerror>
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);
}
