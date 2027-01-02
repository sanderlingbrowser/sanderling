/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use sanderling_calls::IceCandidate;
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};

use crate::dom::bindings::codegen::Bindings::RTCIceCandidateBinding::{
    RTCIceCandidateInit, RTCIceCandidateMethods, RTCIceCandidateType, RTCIceComponent,
    RTCIceProtocol, RTCIceTcpCandidateType,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCIceCandidate {
    reflector_: Reflector,
    candidate: String,
    mid: Option<String>,
    line: Option<u16>,
    username_fragment: Option<String>,
    parts: Option<Parts>,
}

/// What is in the text of a candidate.
#[derive(JSTraceable, MallocSizeOf)]
struct Parts {
    foundation: String,
    component: RTCIceComponent,
    protocol: RTCIceProtocol,
    priority: u32,
    address: String,
    port: u16,
    kind: RTCIceCandidateType,
    tcp_type: Option<RTCIceTcpCandidateType>,
    related_address: Option<String>,
    related_port: Option<u16>,
    username_fragment: Option<String>,
}

/// <https://www.rfc-editor.org/rfc/rfc8839#section-5.1>
fn parse(text: &str) -> Option<Parts> {
    let text = text.strip_prefix("a=").unwrap_or(text).strip_prefix("candidate:")?;
    let mut words = text.split_ascii_whitespace();
    let mut parts = Parts {
        foundation: words.next()?.to_owned(),
        component: match words.next()? {
            "1" => RTCIceComponent::Rtp,
            "2" => RTCIceComponent::Rtcp,
            _ => return None,
        },
        protocol: match words.next()?.to_ascii_lowercase().as_str() {
            "udp" => RTCIceProtocol::Udp,
            "tcp" => RTCIceProtocol::Tcp,
            _ => return None,
        },
        priority: words.next()?.parse().ok()?,
        address: words.next()?.to_owned(),
        port: words.next()?.parse().ok()?,
        kind: match (words.next()?, words.next()?) {
            ("typ", "host") => RTCIceCandidateType::Host,
            ("typ", "srflx") => RTCIceCandidateType::Srflx,
            ("typ", "prflx") => RTCIceCandidateType::Prflx,
            ("typ", "relay") => RTCIceCandidateType::Relay,
            _ => return None,
        },
        tcp_type: None,
        related_address: None,
        related_port: None,
        username_fragment: None,
    };
    while let (Some(name), Some(value)) = (words.next(), words.next()) {
        match name {
            "raddr" => parts.related_address = Some(value.to_owned()),
            "rport" => parts.related_port = value.parse().ok(),
            "ufrag" => parts.username_fragment = Some(value.to_owned()),
            "tcptype" => {
                parts.tcp_type = match value {
                    "active" => Some(RTCIceTcpCandidateType::Active),
                    "passive" => Some(RTCIceTcpCandidateType::Passive),
                    "so" => Some(RTCIceTcpCandidateType::So),
                    _ => None,
                }
            },
            _ => {},
        }
    }
    Some(parts)
}

fn string(text: &Option<DOMString>) -> Option<String> {
    text.as_ref().map(|text| text.to_string())
}

fn dom_string(text: &Option<String>) -> Option<DOMString> {
    text.as_deref().map(DOMString::from)
}

/// What a page gives to `addIceCandidate()`.
pub(crate) fn read(init: &RTCIceCandidateInit) -> IceCandidate {
    IceCandidate {
        candidate: init.candidate.to_string(),
        mid: string(&init.sdpMid),
        line: init.sdpMLineIndex,
        username_fragment: string(&init.usernameFragment),
    }
}

impl RTCIceCandidate {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        candidate: IceCandidate,
    ) -> DomRoot<RTCIceCandidate> {
        let parts = parse(&candidate.candidate);
        let of_text = parts.as_ref().and_then(|parts| parts.username_fragment.clone());
        let candidate = Box::new(RTCIceCandidate {
            reflector_: Reflector::new(),
            mid: candidate.mid,
            line: candidate.line,
            username_fragment: candidate.username_fragment.or(of_text),
            parts,
            candidate: candidate.candidate,
        });
        reflect_dom_object_with_proto(cx, candidate, window, proto)
    }

    fn part<T>(&self, get: impl Fn(&Parts) -> T) -> Option<T> {
        self.parts.as_ref().map(get)
    }
}

impl RTCIceCandidateMethods<crate::DomTypeHolder> for RTCIceCandidate {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        init: &RTCIceCandidateInit,
    ) -> Fallible<DomRoot<RTCIceCandidate>> {
        if init.sdpMid.is_none() && init.sdpMLineIndex.is_none() {
            return Err(Error::Type(
                c"one of sdpMid and sdpMLineIndex must be set".to_owned(),
            ));
        }
        Ok(RTCIceCandidate::new(cx, window, proto, read(init)))
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-candidate>
    fn Candidate(&self) -> DOMString {
        self.candidate.as_str().into()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-sdpmid>
    fn GetSdpMid(&self) -> Option<DOMString> {
        dom_string(&self.mid)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-sdpmlineindex>
    fn GetSdpMLineIndex(&self) -> Option<u16> {
        self.line
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-foundation>
    fn GetFoundation(&self) -> Option<DOMString> {
        self.part(|parts| parts.foundation.as_str().into())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-component>
    fn GetComponent(&self) -> Option<RTCIceComponent> {
        self.part(|parts| parts.component)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-priority>
    fn GetPriority(&self) -> Option<u32> {
        self.part(|parts| parts.priority)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-address>
    fn GetAddress(&self) -> Option<DOMString> {
        self.part(|parts| parts.address.as_str().into())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-protocol>
    fn GetProtocol(&self) -> Option<RTCIceProtocol> {
        self.part(|parts| parts.protocol)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-port>
    fn GetPort(&self) -> Option<u16> {
        self.part(|parts| parts.port)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-type>
    fn GetType(&self) -> Option<RTCIceCandidateType> {
        self.part(|parts| parts.kind)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-tcptype>
    fn GetTcpType(&self) -> Option<RTCIceTcpCandidateType> {
        self.parts.as_ref()?.tcp_type
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-relatedaddress>
    fn GetRelatedAddress(&self) -> Option<DOMString> {
        dom_string(&self.parts.as_ref()?.related_address)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-relatedport>
    fn GetRelatedPort(&self) -> Option<u16> {
        self.parts.as_ref()?.related_port
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-usernamefragment>
    fn GetUsernameFragment(&self) -> Option<DOMString> {
        dom_string(&self.username_fragment)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-relayprotocol>
    fn GetRelayProtocol(&self) -> Option<DOMString> {
        None
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-url>
    fn GetUrl(&self) -> Option<DOMString> {
        None
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicecandidate-tojson>
    fn ToJSON(&self) -> RTCIceCandidateInit {
        RTCIceCandidateInit {
            candidate: self.Candidate(),
            sdpMid: self.GetSdpMid(),
            sdpMLineIndex: self.line,
            usernameFragment: self.GetUsernameFragment(),
        }
    }
}
