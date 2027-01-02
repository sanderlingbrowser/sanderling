/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::codegen::Bindings::RTCDTMFToneChangeEventBinding::{
    RTCDTMFToneChangeEventInit, RTCDTMFToneChangeEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCDTMFToneChangeEvent {
    event: Event,
    tone: String,
}

impl RTCDTMFToneChangeEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: Atom,
        init: &RTCDTMFToneChangeEventInit,
    ) -> DomRoot<RTCDTMFToneChangeEvent> {
        let event = Box::new(RTCDTMFToneChangeEvent {
            event: Event::new_inherited(),
            tone: init.tone.to_string(),
        });
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        let parent = &init.parent;
        event.upcast::<Event>().init_event(name, parent.bubbles, parent.cancelable);
        event
    }
}

impl RTCDTMFToneChangeEventMethods<crate::DomTypeHolder> for RTCDTMFToneChangeEvent {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtmftonechangeevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &RTCDTMFToneChangeEventInit,
    ) -> DomRoot<RTCDTMFToneChangeEvent> {
        Self::new(cx, window, proto, Atom::from(name), init)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtmftonechangeevent-tone>
    fn Tone(&self) -> DOMString {
        self.tone.as_str().into()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
