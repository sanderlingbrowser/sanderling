/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::codegen::Bindings::RTCPeerConnectionIceErrorEventBinding::{
    RTCPeerConnectionIceErrorEventInit, RTCPeerConnectionIceErrorEventMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::event::Event;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCPeerConnectionIceErrorEvent {
    event: Event,
    address: Option<String>,
    port: Option<u16>,
    url: String,
    code: u16,
    text: USVString,
}

impl RTCPeerConnectionIceErrorEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: Atom,
        init: &RTCPeerConnectionIceErrorEventInit,
    ) -> DomRoot<RTCPeerConnectionIceErrorEvent> {
        let event = Box::new(RTCPeerConnectionIceErrorEvent {
            event: Event::new_inherited(),
            address: init.address.as_ref().map(|address| address.to_string()),
            port: init.port,
            url: init.url.to_string(),
            code: init.errorCode,
            text: init.errorText.clone(),
        });
        let event = reflect_dom_object_with_proto(cx, event, window, proto);
        let parent = &init.parent;
        event.upcast::<Event>().init_event(name, parent.bubbles, parent.cancelable);
        event
    }
}

impl RTCPeerConnectionIceErrorEventMethods<crate::DomTypeHolder> for RTCPeerConnectionIceErrorEvent {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &RTCPeerConnectionIceErrorEventInit,
    ) -> DomRoot<RTCPeerConnectionIceErrorEvent> {
        Self::new(cx, window, proto, Atom::from(name), init)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-address>
    fn GetAddress(&self) -> Option<DOMString> {
        self.address.as_deref().map(DOMString::from)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-port>
    fn GetPort(&self) -> Option<u16> {
        self.port
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-url>
    fn Url(&self) -> DOMString {
        self.url.as_str().into()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-errorcode>
    fn ErrorCode(&self) -> u16 {
        self.code
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnectioniceerrorevent-errortext>
    fn ErrorText(&self) -> USVString {
        self.text.clone()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
