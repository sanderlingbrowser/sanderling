/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::RTCIceTransportBinding::RTCIceCandidatePairMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::rtcicecandidate::RTCIceCandidate;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCIceCandidatePair {
    reflector_: Reflector,
    local: Dom<RTCIceCandidate>,
    remote: Dom<RTCIceCandidate>,
}

impl RTCIceCandidatePair {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        local: &RTCIceCandidate,
        remote: &RTCIceCandidate,
    ) -> DomRoot<RTCIceCandidatePair> {
        let pair = Box::new(RTCIceCandidatePair {
            reflector_: Reflector::new(),
            local: Dom::from_ref(local),
            remote: Dom::from_ref(remote),
        });
        reflect_dom_object(cx, pair, window)
    }
}

impl RTCIceCandidatePairMethods<crate::DomTypeHolder> for RTCIceCandidatePair {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidatepair-local>
    fn Local(&self) -> DomRoot<RTCIceCandidate> {
        DomRoot::from_ref(&self.local)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidatepair-remote>
    fn Remote(&self) -> DomRoot<RTCIceCandidate> {
        DomRoot::from_ref(&self.remote)
    }
}
