/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::codegen::Bindings::RTCSctpTransportBinding::{
    RTCSctpTransportMethods, RTCSctpTransportState,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::rtcdtlstransport::RTCDtlsTransport;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCSctpTransport {
    eventtarget: EventTarget,
    transport: Dom<RTCDtlsTransport>,
    state: Cell<RTCSctpTransportState>,
    largest_message: Cell<u32>,
}

impl RTCSctpTransport {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        transport: &RTCDtlsTransport,
    ) -> DomRoot<RTCSctpTransport> {
        let transport = Box::new(RTCSctpTransport {
            eventtarget: EventTarget::new_inherited(),
            transport: Dom::from_ref(transport),
            state: Cell::new(RTCSctpTransportState::Connecting),
            largest_message: Cell::new(0),
        });
        reflect_dom_object(cx, transport, window)
    }

    pub(crate) fn set_largest_message(&self, size: u32) {
        self.largest_message.set(size);
    }

    pub(crate) fn connected(&self, cx: &mut JSContext) {
        if self.state.get() == RTCSctpTransportState::Connecting {
            self.state.set(RTCSctpTransportState::Connected);
            self.upcast::<EventTarget>().fire_event(cx, atom!("statechange"));
        }
    }

    pub(crate) fn close(&self) {
        self.state.set(RTCSctpTransportState::Closed);
    }
}

impl RTCSctpTransportMethods<crate::DomTypeHolder> for RTCSctpTransport {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsctptransport-transport>
    fn Transport(&self) -> DomRoot<RTCDtlsTransport> {
        DomRoot::from_ref(&self.transport)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsctptransport-state>
    fn State(&self) -> RTCSctpTransportState {
        self.state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsctptransport-maxmessagesize>
    fn MaxMessageSize(&self) -> f64 {
        f64::from(self.largest_message.get())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsctptransport-maxchannels>
    fn GetMaxChannels(&self) -> Option<u16> {
        (self.state.get() == RTCSctpTransportState::Connected).then_some(65_534)
    }

    event_handler!(statechange, GetOnstatechange, SetOnstatechange);
}
