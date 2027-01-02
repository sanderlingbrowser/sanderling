/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use net_traits::service_workers::{WireBody, WireBytes, WireResponse};
use script_bindings::cell::DomRefCell;
use script_bindings::conversions::root_from_handlevalue;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::service_workers::{
    FetchAnswer, FetchEventInfo, FromServiceWorker, ServiceWorkerMessage, ServiceWorkerNumber,
};
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::ExtendableEventMethods;
use crate::dom::bindings::codegen::Bindings::FetchEventBinding::{
    FetchEventInit, FetchEventMethods,
};
use crate::dom::bindings::codegen::Bindings::RequestBinding::RequestMethods;
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{ResponseMethods, ResponseType};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::headers::Guard;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::request::Request;
use crate::dom::response::Response;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::dom::stream::readablestream::ReadableStream;
use crate::dom::stream::readablestreamdefaultreader::{BodyPart, ReadableStreamDefaultReader};
use crate::dom::wire::{request_from_wire, response_from_wire, wire_response_without_body};
use crate::fetch::body::BodyMixin;

/// What a [`LazyPromise`] ends with.
enum Settlement {
    Undefined,
    Response(DomRoot<Response>),
    /// A `TypeError`.
    Failure,
}

impl Settlement {
    fn settle(self, cx: &mut JSContext, promise: &RootedPromise) {
        match self {
            Settlement::Undefined => promise.resolve_native(cx, &()),
            Settlement::Response(response) => promise.resolve_native(cx, &*response),
            Settlement::Failure => {
                promise.reject_error(cx, Error::Type(c"The request has failed".to_owned()));
                // Few scripts care, so it is no unhandled rejection.
                promise.set_promise_is_handled(cx);
            },
        }
    }
}

/// A promise that most scripts never look at, so it is only made when they do.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum LazyPromise {
    Pending,
    Undefined,
    Response(Dom<Response>),
    Failure,
    /// A script has it. It may be pending.
    Made(TracedPromise),
}

/// <https://w3c.github.io/ServiceWorker/#fetchevent>
#[dom_struct]
pub(crate) struct FetchEvent {
    event: ExtendableEvent,
    request: Dom<Request>,
    client_id: String,
    resulting_client_id: String,
    replaces_client_id: String,
    preload_response: DomRefCell<LazyPromise>,
    waits_for_preload: Cell<bool>,
    handled: DomRefCell<LazyPromise>,
    /// <https://w3c.github.io/ServiceWorker/#fetchevent-respond-with-entered-flag>
    is_respond_with_entered: Cell<bool>,
    /// Whether nobody wants the answer any longer.
    is_aborted: Cell<bool>,
    /// Reads the body of the answer.
    body_reader: MutNullableDom<ReadableStreamDefaultReader>,
}

impl FetchEvent {
    #[expect(clippy::too_many_arguments)]
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        request: &Request,
        client_ids: [String; 3],
        preload_response: LazyPromise,
        handled: LazyPromise,
    ) -> DomRoot<FetchEvent> {
        let [client_id, resulting_client_id, replaces_client_id] = client_ids;
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(FetchEvent {
                event: ExtendableEvent::new_inherited(),
                request: Dom::from_ref(request),
                client_id,
                resulting_client_id,
                replaces_client_id,
                preload_response: DomRefCell::new(preload_response),
                waits_for_preload: Cell::new(false),
                handled: DomRefCell::new(handled),
                is_respond_with_entered: Cell::new(false),
                is_aborted: Cell::new(false),
                body_reader: Default::default(),
            }),
            worker,
            proto,
        );
        event
            .upcast::<Event>()
            .init_event(type_, bubbles, cancelable);
        event
    }

    /// <https://w3c.github.io/ServiceWorker/#handle-fetch>, step 27.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn dispatch(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
        info: FetchEventInfo,
    ) {
        let global = worker.upcast::<GlobalScope>();
        let request = request_from_wire(cx, global, info.request, Guard::Immutable);
        request.set_reload_navigation(info.is_reload);
        request.set_passed_on(info.passed_on);
        let event = Self::new_with_proto(
            cx,
            worker,
            None,
            atom!("fetch"),
            false,
            true,
            &request,
            [
                info.client_id,
                info.resulting_client_id,
                info.replaces_client_id,
            ],
            if info.has_preload {
                LazyPromise::Pending
            } else {
                LazyPromise::Undefined
            },
            LazyPromise::Pending,
        );
        event.waits_for_preload.set(info.has_preload);
        worker.add_fetch_event(number, &event);
        event.event.fire(cx, worker, number);
        if !event.is_respond_with_entered.get() {
            // Step 27.13. If event’s respond-with entered flag is unset, then:
            if event.upcast::<Event>().DefaultPrevented() {
                // If event’s canceled flag is set, return a network error.
                event.settle_handled(cx, false);
                event.send_answer(FetchAnswer::Failed);
            } else {
                event.settle_handled(cx, true);
                event.send_answer(FetchAnswer::NotHandled);
            }
        }
        event.event.end_if_done();
    }

    fn send(&self, make: impl FnOnce(ServiceWorkerNumber) -> FromServiceWorker) {
        if let Some(number) = self.event.number() {
            self.global()
                .send_to_service_workers(ServiceWorkerMessage::FromWorker(make(number)));
        }
    }

    fn send_answer(&self, answer: FetchAnswer) {
        self.send(|number| FromServiceWorker::FetchAnswer(number, Box::new(answer)));
    }

    fn settle_handled(&self, cx: &mut JSContext, is_fine: bool) {
        let settlement = if is_fine {
            Settlement::Undefined
        } else {
            Settlement::Failure
        };
        Self::settle(cx, &self.handled, settlement);
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn settle(cx: &mut JSContext, slot: &DomRefCell<LazyPromise>, settlement: Settlement) {
        // Settling can run script, so nothing may be borrowed then.
        let promise = match &*slot.borrow() {
            LazyPromise::Made(promise) => Some(promise.root(cx)),
            _ => None,
        };
        if let Some(promise) = promise {
            return settlement.settle(cx, &promise);
        }
        *slot.borrow_mut() = match settlement {
            Settlement::Undefined => LazyPromise::Undefined,
            Settlement::Response(response) => LazyPromise::Response(Dom::from_ref(&*response)),
            Settlement::Failure => LazyPromise::Failure,
        };
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn get_promise(&self, cx: &mut JSContext, slot: &DomRefCell<LazyPromise>) -> RootedPromise {
        let settlement = match &*slot.borrow() {
            LazyPromise::Made(promise) => return promise.root(cx),
            LazyPromise::Pending => None,
            LazyPromise::Undefined => Some(Settlement::Undefined),
            LazyPromise::Response(response) => {
                Some(Settlement::Response(DomRoot::from_ref(&**response)))
            },
            LazyPromise::Failure => Some(Settlement::Failure),
        };
        let promise = Promise::new(cx, &self.global());
        *slot.borrow_mut() = LazyPromise::Made(promise.to_traced());
        if let Some(settlement) = settlement {
            settlement.settle(cx, &promise);
        }
        promise
    }

    /// Whether the answer to the request that goes out at the same time still has to come.
    pub(crate) fn waits_for_preload(&self) -> bool {
        self.waits_for_preload.get()
    }

    pub(crate) fn receive_preload(&self, cx: &mut JSContext, response: Option<Box<WireResponse>>) {
        if !self.waits_for_preload.replace(false) {
            return;
        }
        let settlement = match response {
            Some(response) => {
                Settlement::Response(response_from_wire(cx, &self.global(), *response))
            },
            None => Settlement::Failure,
        };
        Self::settle(cx, &self.preload_response, settlement);
    }

    /// Nobody waits for the answer any longer.
    pub(crate) fn abort(&self, cx: &mut CurrentRealm) {
        if self.is_aborted.replace(true) {
            return;
        }
        self.request
            .Signal()
            .signal_abort(cx, HandleValue::undefined());
        if let Some(reader) = self.body_reader.take() {
            reader.cancel_natively(cx);
        }
        // The browser has forgotten the request, so it needs no end of the body.
        self.event.set_is_sending_body(false);
    }

    /// Step 10 of <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>, upon
    /// rejection.
    fn fail(&self, cx: &mut JSContext) {
        self.settle_handled(cx, false);
        self.send_answer(FetchAnswer::Failed);
    }

    /// Step 11 of <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>, upon
    /// fulfillment.
    fn answer(&self, cx: &mut JSContext, value: HandleValue) {
        // Step 11.1. If response is not a Response object, then set the respond-with error flag.
        let Ok(response) = root_from_handlevalue::<Response>(cx, value) else {
            warn!("respondWith got something that is no response");
            return self.fail(cx);
        };
        // An answer that `Response.error()` has made is a network error. One with a body that was
        // used or is locked is of no use either.
        if response.Type() == ResponseType::Error || response.is_unusable() {
            warn!("respondWith got an error or a response with a used body");
            return self.fail(cx);
        }
        let mut wire = wire_response_without_body(cx, &response);
        let mut stream = None;
        if !wire.kind.is_opaque() &&
            let Some(body) = response.body()
        {
            // What is here already goes along.
            if let Some(bytes) = take_whole_body(cx, &body) {
                wire.body = WireBody::Bytes(WireBytes::new(bytes));
            } else {
                stream = Some(body);
            }
        }
        self.settle_handled(cx, true);

        // The rest follows as it comes, so that the page does not wait for the end.
        let reader = match stream {
            None => None,
            Some(stream) => match stream.acquire_default_reader(cx) {
                Ok(reader) => Some(reader),
                Err(_) => return self.send_answer(FetchAnswer::Failed),
            },
        };
        self.send_answer(FetchAnswer::Response {
            response: wire,
            is_streamed: reader.is_some(),
        });
        let Some(reader) = reader else {
            return;
        };
        if self.is_aborted.get() {
            return reader.cancel_natively(cx);
        }
        self.event.set_is_sending_body(true);
        self.body_reader.set(Some(&reader));
        // This keeps the event alive while the body comes.
        let event = Trusted::new(self);
        reader.read_parts(
            cx,
            Rc::new(move |part| {
                event.root().send_part(part);
            }),
        );
    }

    fn send_part(&self, part: BodyPart) {
        if self.is_aborted.get() {
            return;
        }
        let is_fine = match part {
            BodyPart::Bytes(bytes) => {
                return self
                    .send(|number| FromServiceWorker::BodyPart(number, WireBytes::new(bytes)));
            },
            BodyPart::End => true,
            BodyPart::Failure => false,
        };
        self.send(|number| FromServiceWorker::BodyEnd(number, is_fine));
        self.body_reader.set(None);
        self.event.set_is_sending_body(false);
    }
}

/// The body, if all of it is in memory. It counts as used then.
fn take_whole_body(cx: &mut JSContext, stream: &ReadableStream) -> Option<Vec<u8>> {
    let bytes = if stream.is_closed() {
        Vec::new()
    } else if stream.is_readable() && stream.in_memory() {
        stream.in_memory_bytes(cx)?
    } else {
        return None;
    };
    stream.set_is_disturbed(true);
    Some(bytes)
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct RespondWithHandler {
    event: Dom<FetchEvent>,
    is_rejection: bool,
}

impl js::gc::Rootable for RespondWithHandler {}

impl Callback for RespondWithHandler {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        if self.is_rejection {
            self.event.fail(cx);
        } else {
            self.event.answer(cx, value);
        }
    }
}

impl FetchEventMethods<crate::DomTypeHolder> for FetchEvent {
    /// <https://w3c.github.io/ServiceWorker/#fetchevent>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &FetchEventInit,
    ) -> Fallible<DomRoot<FetchEvent>> {
        Ok(Self::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
            &init.request,
            [
                init.clientId.to_string(),
                init.resultingClientId.to_string(),
                init.replacesClientId.to_string(),
            ],
            init.preloadResponse
                .as_ref()
                .map_or(LazyPromise::Undefined, |promise| {
                    LazyPromise::Made(promise.clone())
                }),
            init.handled
                .as_ref()
                .map_or(LazyPromise::Pending, |promise| {
                    LazyPromise::Made(promise.clone())
                }),
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-request>
    fn Request(&self) -> DomRoot<Request> {
        DomRoot::from_ref(&*self.request)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-preloadresponse>
    fn PreloadResponse(&self, cx: &mut JSContext) -> RootedPromise {
        self.get_promise(cx, &self.preload_response)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-clientid>
    fn ClientId(&self) -> DOMString {
        self.client_id.as_str().into()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-resultingclientid>
    fn ResultingClientId(&self) -> DOMString {
        self.resulting_client_id.as_str().into()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-replacesclientid>
    fn ReplacesClientId(&self) -> DOMString {
        self.replaces_client_id.as_str().into()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-handled>
    fn Handled(&self, cx: &mut JSContext) -> RootedPromise {
        self.get_promise(cx, &self.handled)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-respondwith>
    fn RespondWith(&self, cx: &mut CurrentRealm, promise: &Promise) -> ErrorResult {
        // Step 2. If event’s dispatch flag is unset, throw an "InvalidStateError" DOMException.
        if !self.upcast::<Event>().dispatching() {
            return Err(Error::InvalidState(Some(
                "respondWith must be called while the event is dispatched".into(),
            )));
        }
        // Step 3. If event’s respond-with entered flag is set, throw an "InvalidStateError"
        // DOMException.
        if self.is_respond_with_entered.get() {
            return Err(Error::InvalidState(Some(
                "respondWith was called before".into(),
            )));
        }
        // The handler has to come before that of the lifetime, so that the answer is on its way
        // before the end of the event. An event of a script is refused below, before it is used.
        if self.event.IsTrusted() {
            let handler = PromiseNativeHandler::new(
                cx,
                &self.global(),
                Some(Box::new(RespondWithHandler {
                    event: Dom::from_ref(self),
                    is_rejection: false,
                })),
                Some(Box::new(RespondWithHandler {
                    event: Dom::from_ref(self),
                    is_rejection: true,
                })),
            );
            promise.append_native_handler(cx, &handler);
        }
        // Step 4. Add lifetime promise r to event.
        self.event.add_lifetime_promise(cx, promise)?;
        // Step 5. Set event’s stop propagation flag and stop immediate propagation flag.
        self.upcast::<Event>().StopImmediatePropagation();
        // Step 6. Set event’s respond-with entered flag.
        self.is_respond_with_entered.set(true);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
