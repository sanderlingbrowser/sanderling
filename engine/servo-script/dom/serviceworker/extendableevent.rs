/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::service_workers::ServiceWorkerNumber;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::{
    ExtendableEventInit, ExtendableEventMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::promise::Promise;
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::runtime::job_queue::MicrotaskRunnable;

/// <https://w3c.github.io/ServiceWorker/#extendableevent-interface>
#[dom_struct]
pub(crate) struct ExtendableEvent {
    event: Event,
    /// <https://w3c.github.io/ServiceWorker/#extendableevent-pending-promises-count>
    pending_promises: Cell<usize>,
    /// Whether one of the promises was rejected.
    has_failed: Cell<bool>,
    /// Whether the browser still gets the body of an answer. This does not keep the event active,
    /// but the worker must not end before.
    is_sending_body: Cell<bool>,
    /// What the browser knows the event as, until it is over. `None` for events of scripts.
    number: Cell<Option<ServiceWorkerNumber>>,
}

impl ExtendableEvent {
    pub(crate) fn new_inherited() -> ExtendableEvent {
        ExtendableEvent {
            event: Event::new_inherited(),
            pending_promises: Cell::new(0),
            has_failed: Cell::new(false),
            is_sending_body: Cell::new(false),
            number: Cell::new(None),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        Self::new_with_proto(cx, worker, None, type_, bubbles, cancelable)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(ExtendableEvent::new_inherited()),
            worker,
            proto,
        );
        ev.upcast::<Event>().init_event(type_, bubbles, cancelable);
        ev
    }

    /// Fires an event of the browser. The browser hears of it when the event is over, with
    /// everything that `waitUntil` was given. The caller has to call [`Self::end_if_done`] after
    /// this.
    pub(crate) fn fire(
        &self,
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
    ) {
        self.number.set(Some(number));
        worker.begin_event();
        self.upcast::<Event>().fire(cx, worker.upcast());
    }

    pub(crate) fn number(&self) -> Option<ServiceWorkerNumber> {
        self.number.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#extendableevent-active>
    fn is_active(&self) -> bool {
        // The browser has the time-out. It ends the whole worker.
        self.event.dispatching() || self.pending_promises.get() > 0
    }

    pub(crate) fn set_is_sending_body(&self, is_sending_body: bool) {
        self.is_sending_body.set(is_sending_body);
        if !is_sending_body {
            self.end_if_done();
        }
    }

    /// Tells the browser that the event is over, if it is.
    pub(crate) fn end_if_done(&self) {
        if self.is_active() || self.is_sending_body.get() {
            return;
        }
        if let Some(number) = self.number.take() &&
            let Some(worker) = self.global().downcast::<ServiceWorkerGlobalScope>()
        {
            worker.end_event(number, !self.has_failed.get());
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#extendableevent-add-lifetime-promise>
    pub(crate) fn add_lifetime_promise(
        &self,
        cx: &mut CurrentRealm,
        promise: &Promise,
    ) -> ErrorResult {
        // Step 1. If event’s isTrusted attribute is false, throw an "InvalidStateError"
        // DOMException.
        if !self.event.IsTrusted() {
            return Err(Error::InvalidState(Some(
                "Only events of the browser can be extended".into(),
            )));
        }
        // Step 2. If event is not active, throw an "InvalidStateError" DOMException.
        if !self.is_active() {
            return Err(Error::InvalidState(Some("The event is over".into())));
        }
        // Step 3. Add promise to event’s extend lifetime promises.
        // Step 4. Increment event’s pending promises count by one.
        self.pending_promises.set(self.pending_promises.get() + 1);
        // Step 5. Upon fulfillment or rejection of promise, queue a microtask.
        let global = self.global();
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(LifetimePromiseHandler {
                event: Dom::from_ref(self),
                is_rejection: false,
            })),
            Some(Box::new(LifetimePromiseHandler {
                event: Dom::from_ref(self),
                is_rejection: true,
            })),
        );
        promise.append_native_handler(cx, &handler);
        Ok(())
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct LifetimePromiseHandler {
    event: Dom<ExtendableEvent>,
    is_rejection: bool,
}

impl js::gc::Rootable for LifetimePromiseHandler {}

impl Callback for LifetimePromiseHandler {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn callback(&self, cx: &mut CurrentRealm, _: HandleValue) {
        if self.is_rejection {
            self.event.has_failed.set(true);
        }
        // Other reactions to the same promise may still extend the event.
        self.event.global().enqueue_microtask(
            cx,
            Box::new(EndLifetimePromiseMicrotask {
                event: Dom::from_ref(&*self.event),
            }),
        );
    }
}

/// Step 5 of <https://w3c.github.io/ServiceWorker/#extendableevent-add-lifetime-promise>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct EndLifetimePromiseMicrotask {
    event: Dom<ExtendableEvent>,
}

impl MicrotaskRunnable for EndLifetimePromiseMicrotask {
    fn handler(&self, _: &mut JSContext) {
        // Step 5.1. Decrement event’s pending promises count by one.
        let pending_promises = self.event.pending_promises.get();
        self.event
            .pending_promises
            .set(pending_promises.saturating_sub(1));
        self.event.end_if_done();
    }
}

impl ExtendableEventMethods<crate::DomTypeHolder> for ExtendableEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-extendableevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableEventInit,
    ) -> Fallible<DomRoot<ExtendableEvent>> {
        Ok(ExtendableEvent::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-waituntil>
    fn WaitUntil(&self, cx: &mut CurrentRealm, promise: &Promise) -> ErrorResult {
        self.add_lifetime_promise(cx, promise)
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
