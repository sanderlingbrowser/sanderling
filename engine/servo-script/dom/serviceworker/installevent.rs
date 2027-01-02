/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::service_workers::ServiceWorkerNumber;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::{
    ExtendableEventInit, ExtendableEventMethods,
};
use crate::dom::bindings::codegen::Bindings::InstallEventBinding::InstallEventMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

/// <https://w3c.github.io/ServiceWorker/#installevent>
#[dom_struct]
pub(crate) struct InstallEvent {
    event: ExtendableEvent,
}

impl InstallEvent {
    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<InstallEvent> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(InstallEvent {
                event: ExtendableEvent::new_inherited(),
            }),
            worker,
            proto,
        );
        event
            .upcast::<Event>()
            .init_event(type_, bubbles, cancelable);
        event
    }

    /// <https://w3c.github.io/ServiceWorker/#installation-algorithm>, step 11.3.1.
    pub(crate) fn dispatch(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
    ) {
        let event = Self::new_with_proto(cx, worker, None, Atom::from("install"), false, false);
        let event = event.upcast::<ExtendableEvent>();
        event.fire(cx, worker, number);
        event.end_if_done();
    }
}

impl InstallEventMethods<crate::DomTypeHolder> for InstallEvent {
    /// <https://w3c.github.io/ServiceWorker/#installevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableEventInit,
    ) -> Fallible<DomRoot<InstallEvent>> {
        Ok(Self::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
