/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::service_workers::ServiceWorkerNumber;
use stylo_atoms::Atom;

use crate::dom::bindings::buffer_source::get_buffer_source_copy;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::ExtendableEventMethods;
use crate::dom::bindings::codegen::Bindings::PushEventBinding::{PushEventInit, PushEventMethods};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBufferOrUSVString as Data;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::pushmessagedata::PushMessageData;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

/// Added for Sanderling: a site's server has sent a message, maybe while no page of it was open.
///
/// <https://w3c.github.io/push-api/#pushevent-interface>
#[dom_struct]
pub(crate) struct PushEvent {
    event: ExtendableEvent,
    data: Option<Dom<PushMessageData>>,
}

impl PushEvent {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        data: Option<Vec<u8>>,
    ) -> DomRoot<PushEvent> {
        let global = worker.upcast::<GlobalScope>();
        let data = data.map(|data| PushMessageData::new(cx, global, data));
        let event = Box::new(PushEvent {
            event: ExtendableEvent::new_inherited(),
            data: data.as_deref().map(Dom::from_ref),
        });
        let event = reflect_dom_object_with_proto(cx, event, worker, proto);
        event
            .upcast::<Event>()
            .init_event(type_, bubbles, cancelable);
        event
    }

    /// <https://w3c.github.io/push-api/#receiving-push-messages>
    pub(crate) fn dispatch(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
        data: Option<Vec<u8>>,
    ) {
        let event = Self::new_with_proto(cx, worker, None, Atom::from("push"), false, false, data);
        let event = event.upcast::<ExtendableEvent>();
        event.fire(cx, worker, number);
        event.end_if_done();
    }
}

impl PushEventMethods<crate::DomTypeHolder> for PushEvent {
    /// <https://w3c.github.io/push-api/#dom-pushevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &PushEventInit,
    ) -> Fallible<DomRoot<PushEvent>> {
        let data = init.data.as_ref().map(|data| match data {
            Data::USVString(text) => text.0.clone().into_bytes(),
            Data::ArrayBuffer(buffer) => get_buffer_source_copy(buffer.into()),
            Data::ArrayBufferView(view) => get_buffer_source_copy(view.into()),
        });
        Ok(Self::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
            data,
        ))
    }

    /// <https://w3c.github.io/push-api/#dom-pushevent-data>
    fn GetData(&self) -> Option<DomRoot<PushMessageData>> {
        self.data.as_ref().map(|data| DomRoot::from_ref(&**data))
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
