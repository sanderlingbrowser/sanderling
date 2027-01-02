/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_calls::DtlsState;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::codegen::Bindings::RTCDtlsTransportBinding::{
    RTCDtlsTransportMethods, RTCDtlsTransportState,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::rtcicetransport::RTCIceTransport;
use crate::dom::window::Window;

/// There is one for each connection, because all goes together (BUNDLE).
#[dom_struct]
pub(crate) struct RTCDtlsTransport {
    eventtarget: EventTarget,
    ice: Dom<RTCIceTransport>,
    state: Cell<RTCDtlsTransportState>,
}

impl RTCDtlsTransport {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<RTCDtlsTransport> {
        let ice = RTCIceTransport::new(cx, window);
        let transport = Box::new(RTCDtlsTransport {
            eventtarget: EventTarget::new_inherited(),
            ice: Dom::from_ref(&*ice),
            state: Cell::new(RTCDtlsTransportState::New),
        });
        reflect_dom_object(cx, transport, window)
    }

    pub(crate) fn ice(&self) -> &RTCIceTransport {
        &self.ice
    }

    pub(crate) fn heard(&self, cx: &mut JSContext, state: DtlsState) {
        let state = match state {
            DtlsState::New => RTCDtlsTransportState::New,
            DtlsState::Connecting => RTCDtlsTransportState::Connecting,
            DtlsState::Connected => RTCDtlsTransportState::Connected,
            DtlsState::Closed => RTCDtlsTransportState::Closed,
            DtlsState::Failed => RTCDtlsTransportState::Failed,
        };
        if self.state.replace(state) != state {
            self.upcast::<EventTarget>().fire_event(cx, atom!("statechange"));
        }
    }

    pub(crate) fn close(&self) {
        self.state.set(RTCDtlsTransportState::Closed);
        self.ice.close();
    }
}

impl RTCDtlsTransportMethods<crate::DomTypeHolder> for RTCDtlsTransport {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtlstransport-icetransport>
    fn IceTransport(&self) -> DomRoot<RTCIceTransport> {
        DomRoot::from_ref(&self.ice)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcdtlstransport-state>
    fn State(&self) -> RTCDtlsTransportState {
        self.state.get()
    }

    event_handler!(statechange, GetOnstatechange, SetOnstatechange);
    event_handler!(error, GetOnerror, SetOnerror);
}
