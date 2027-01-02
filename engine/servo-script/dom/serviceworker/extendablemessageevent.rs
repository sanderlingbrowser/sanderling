/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, NullValue, UndefinedValue};
use js::rust::{HandleObject, HandleValue, MutableHandleValue};
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::StructuredSerializedData;
use servo_constellation_traits::service_workers::{
    ServiceWorkerMessageSource, ServiceWorkerNumber,
};
use servo_url::ImmutableOrigin;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::ExtendableEventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableMessageEventBinding::{
    ExtendableMessageEventInit, ExtendableMessageEventMethods,
};
use crate::dom::bindings::codegen::UnionTypes::ClientOrServiceWorkerOrMessagePort;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::frozenarray::CachedFrozenArray;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::client::Client;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::messageport::MessagePort;
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

/// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-source>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum MessageSource {
    Client(Dom<Client>),
    ServiceWorker(Dom<ServiceWorker>),
    MessagePort(Dom<MessagePort>),
}

impl From<&ClientOrServiceWorkerOrMessagePort> for MessageSource {
    fn from(value: &ClientOrServiceWorkerOrMessagePort) -> Self {
        match value {
            ClientOrServiceWorkerOrMessagePort::Client(client) => {
                MessageSource::Client(Dom::from_ref(client))
            },
            ClientOrServiceWorkerOrMessagePort::ServiceWorker(sw) => {
                MessageSource::ServiceWorker(Dom::from_ref(sw))
            },
            ClientOrServiceWorkerOrMessagePort::MessagePort(port) => {
                MessageSource::MessagePort(Dom::from_ref(port))
            },
        }
    }
}

impl From<&MessageSource> for ClientOrServiceWorkerOrMessagePort {
    fn from(value: &MessageSource) -> Self {
        match value {
            MessageSource::Client(client) => {
                ClientOrServiceWorkerOrMessagePort::Client(DomRoot::from_ref(client))
            },
            MessageSource::ServiceWorker(sw) => {
                ClientOrServiceWorkerOrMessagePort::ServiceWorker(DomRoot::from_ref(sw))
            },
            MessageSource::MessagePort(port) => {
                ClientOrServiceWorkerOrMessagePort::MessagePort(DomRoot::from_ref(port))
            },
        }
    }
}

#[dom_struct]
#[expect(non_snake_case)]
pub(crate) struct ExtendableMessageEvent {
    /// <https://w3c.github.io/ServiceWorker/#extendableevent>
    event: ExtendableEvent,
    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-data>
    #[ignore_malloc_size_of = "mozjs"]
    data: Heap<JSVal>,
    /// <https://w3c.github.io/ServiceWorker/#extendablemessage-event-origin>
    origin: TracedDOMString,
    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-lasteventid>
    lastEventId: TracedDOMString,
    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-source>
    source: Option<MessageSource>,
    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-ports>
    ports: Vec<Dom<MessagePort>>,
    frozen_ports: CachedFrozenArray,
}

#[expect(non_snake_case)]
impl ExtendableMessageEvent {
    pub(crate) fn new_inherited(
        origin: DOMString,
        lastEventId: DOMString,
        source: Option<&ClientOrServiceWorkerOrMessagePort>,
        ports: Vec<DomRoot<MessagePort>>,
    ) -> ExtendableMessageEvent {
        ExtendableMessageEvent {
            event: ExtendableEvent::new_inherited(),
            data: Heap::default(),
            origin: origin.traced(),
            lastEventId: lastEventId.traced(),
            source: source.map(Into::into),
            ports: ports
                .into_iter()
                .map(|port| Dom::from_ref(&*port))
                .collect(),
            frozen_ports: CachedFrozenArray::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        data: HandleValue,
        origin: DOMString,
        lastEventId: DOMString,
        source: Option<&ClientOrServiceWorkerOrMessagePort>,
        ports: Vec<DomRoot<MessagePort>>,
    ) -> DomRoot<ExtendableMessageEvent> {
        let ev = Box::new(ExtendableMessageEvent::new_inherited(
            origin,
            lastEventId,
            source,
            ports,
        ));
        let ev = reflect_dom_object_with_proto(cx, ev, global, proto);
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        ev.data.set(data.get());

        ev
    }

    /// Fires the event for a message that the browser has passed on.
    ///
    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworker-postmessage-message-options>, from
    /// step 6.4 on.
    pub(crate) fn dispatch(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
        source: ServiceWorkerMessageSource,
        origin: ImmutableOrigin,
        data: StructuredSerializedData,
    ) {
        let global = worker.upcast::<GlobalScope>();
        let source = match source {
            ServiceWorkerMessageSource::Client(info) => {
                ClientOrServiceWorkerOrMessagePort::Client(Client::new(cx, global, info))
            },
            ServiceWorkerMessageSource::Worker(info) => {
                ClientOrServiceWorkerOrMessagePort::ServiceWorker(global.service_worker(cx, &info))
            },
        };
        rooted!(&in(cx) let mut message = UndefinedValue());
        let (type_, ports) = match structuredclone::read_for_event(cx, global, data, message.handle_mut()) {
            Some(ports) => (atom!("message"), ports),
            None => {
                message.set(NullValue());
                (atom!("messageerror"), Vec::new())
            },
        };
        let event = ExtendableMessageEvent::new_with_proto(
            cx,
            global,
            None,
            type_,
            false,
            false,
            message.handle(),
            origin.ascii_serialization().into(),
            DOMString::new(),
            Some(&source),
            ports,
        );
        let event = event.upcast::<ExtendableEvent>();
        event.fire(cx, worker, number);
        event.end_if_done();
    }
}

impl ExtendableMessageEventMethods<crate::DomTypeHolder> for ExtendableMessageEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-extendablemessageevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableMessageEventInit,
    ) -> Fallible<DomRoot<ExtendableMessageEvent>> {
        let global = worker.upcast::<GlobalScope>();
        let ev = ExtendableMessageEvent::new_with_proto(
            cx,
            global,
            proto,
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
            init.data.as_handle_value(),
            init.origin.clone(),
            init.lastEventId.clone(),
            init.source.as_ref().and_then(Option::as_ref),
            init.ports
                .iter()
                .map(|port| DomRoot::from_ref(&**port))
                .collect(),
        );
        Ok(ev)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-data>
    fn Data(&self, _cx: &mut JSContext, mut retval: MutableHandleValue) {
        retval.set(self.data.get())
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-origin>
    fn Origin(&self) -> DOMString {
        self.origin.clone().root()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-lasteventid>
    fn LastEventId(&self) -> DOMString {
        self.lastEventId.clone().root()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-extendablemessageevent-source>
    fn GetSource(&self) -> Option<ClientOrServiceWorkerOrMessagePort> {
        self.source.as_ref().map(Into::into)
    }

    /// <https://w3c.github.io/ServiceWorker/#extendablemessage-event-ports>
    fn Ports(&self, cx: &mut JSContext, retval: MutableHandleValue) {
        self.frozen_ports.get_or_init(
            cx,
            || {
                self.ports
                    .iter()
                    .map(|port| DomRoot::from_ref(&**port))
                    .collect()
            },
            retval,
        );
    }
}
