/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use js::typedarray::HeapArrayBuffer;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::trace::RootedTraceableBox;
use stylo_atoms::Atom;

use crate::dom::authenticatorresponse::Bytes;
use crate::dom::bindings::codegen::Bindings::EncryptedMediaBinding::{
    MediaEncryptedEventInit, MediaEncryptedEventMethods,
};
use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::window::Window;

/// Added for Sanderling: <https://w3c.github.io/encrypted-media/#mediaencryptedevent>
#[dom_struct]
pub(crate) struct MediaEncryptedEvent {
    event: Event,
    kind: DOMString,
    data: Option<Bytes>,
}

impl MediaEncryptedEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        kind: &str,
        data: Option<Vec<u8>>,
    ) -> DomRoot<MediaEncryptedEvent> {
        let type_ = Atom::from("encrypted");
        Self::new_with_proto(cx, window, None, type_, false, false, kind.to_owned(), data)
    }

    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        kind: String,
        data: Option<Vec<u8>>,
    ) -> DomRoot<MediaEncryptedEvent> {
        let event = MediaEncryptedEvent {
            event: Event::new_inherited(),
            kind: kind.into(),
            data: data.map(Bytes::new),
        };
        let event = reflect_dom_object_with_proto(cx, Box::new(event), window, proto);
        event.upcast::<Event>().init_event(type_, bubbles, cancelable);
        event
    }
}

impl MediaEncryptedEventMethods<crate::DomTypeHolder> for MediaEncryptedEvent {
    /// <https://w3c.github.io/encrypted-media/#dom-mediaencryptedevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &MediaEncryptedEventInit,
    ) -> DomRoot<MediaEncryptedEvent> {
        let data = init.initData.as_ref().and_then(|data| data.to_vec());
        Self::new_with_proto(
            cx,
            window,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
            init.initDataType.to_string(),
            data,
        )
    }

    /// <https://w3c.github.io/encrypted-media/#dom-mediaencryptedevent-initdatatype>
    fn InitDataType(&self) -> DOMString {
        self.kind.clone()
    }

    /// <https://w3c.github.io/encrypted-media/#dom-mediaencryptedevent-initdata>
    fn GetInitData(&self, cx: &mut JSContext) -> Option<RootedTraceableBox<HeapArrayBuffer>> {
        self.data.as_ref().map(|data| data.buffer(cx))
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
