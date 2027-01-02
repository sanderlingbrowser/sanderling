/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use sanderling_calls::SdpType;
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};

use crate::dom::bindings::codegen::Bindings::RTCSessionDescriptionBinding::{
    RTCSdpType, RTCSessionDescriptionInit, RTCSessionDescriptionMethods,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;

pub(crate) fn sdp_type(kind: RTCSdpType) -> SdpType {
    match kind {
        RTCSdpType::Offer => SdpType::Offer,
        RTCSdpType::Pranswer => SdpType::Pranswer,
        RTCSdpType::Answer => SdpType::Answer,
        RTCSdpType::Rollback => SdpType::Rollback,
    }
}

#[dom_struct]
pub(crate) struct RTCSessionDescription {
    reflector_: Reflector,
    kind: RTCSdpType,
    sdp: String,
}

impl RTCSessionDescription {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        kind: RTCSdpType,
        sdp: String,
    ) -> DomRoot<RTCSessionDescription> {
        let description = RTCSessionDescription { reflector_: Reflector::new(), kind, sdp };
        reflect_dom_object_with_proto(cx, Box::new(description), window, proto)
    }

    pub(crate) fn is(&self, kind: RTCSdpType, sdp: &str) -> bool {
        self.kind == kind && self.sdp == sdp
    }
}

impl RTCSessionDescriptionMethods<crate::DomTypeHolder> for RTCSessionDescription {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsessiondescription-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        init: &RTCSessionDescriptionInit,
    ) -> DomRoot<RTCSessionDescription> {
        RTCSessionDescription::new(cx, window, proto, init.type_, init.sdp.to_string())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsessiondescription-type>
    fn Type(&self) -> RTCSdpType {
        self.kind
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcsessiondescription-sdp>
    fn Sdp(&self) -> DOMString {
        self.sdp.as_str().into()
    }
}
