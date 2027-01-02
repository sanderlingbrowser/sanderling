/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_calls::{Codec, CodecName, Direction, Handle, TransceiverId};
use sanderling_media::call::CallMedia;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_media::streams::MediaStreamType;

use crate::dom::bindings::codegen::Bindings::RTCRtpSenderBinding::RTCRtpCodec;
use crate::dom::bindings::codegen::Bindings::RTCRtpTransceiverBinding::{
    RTCRtpTransceiverDirection, RTCRtpTransceiverMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::pagecalls::error_of;
use crate::dom::rtcpeerconnection::RTCPeerConnection;
use crate::dom::rtcrtpreceiver::RTCRtpReceiver;
use crate::dom::rtcrtpsender::RTCRtpSender;
use crate::dom::window::Window;

/// None for "stopped", which only `stop()` sets.
pub(crate) fn direction_of(direction: RTCRtpTransceiverDirection) -> Option<Direction> {
    Some(match direction {
        RTCRtpTransceiverDirection::Sendrecv => Direction::SendRecv,
        RTCRtpTransceiverDirection::Sendonly => Direction::SendOnly,
        RTCRtpTransceiverDirection::Recvonly => Direction::RecvOnly,
        RTCRtpTransceiverDirection::Inactive => Direction::Inactive,
        RTCRtpTransceiverDirection::Stopped => return None,
    })
}

fn shown(direction: Direction) -> RTCRtpTransceiverDirection {
    match direction {
        Direction::SendRecv => RTCRtpTransceiverDirection::Sendrecv,
        Direction::SendOnly => RTCRtpTransceiverDirection::Sendonly,
        Direction::RecvOnly => RTCRtpTransceiverDirection::Recvonly,
        Direction::Inactive => RTCRtpTransceiverDirection::Inactive,
    }
}

/// The state of it is in the connection.
#[dom_struct]
pub(crate) struct RTCRtpTransceiver {
    reflector_: Reflector,
    connection: Dom<RTCPeerConnection>,
    #[no_trace]
    #[ignore_malloc_size_of = "is only a number"]
    id: TransceiverId,
    sender: Dom<RTCRtpSender>,
    receiver: Dom<RTCRtpReceiver>,
}

impl RTCRtpTransceiver {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        connection: &RTCPeerConnection,
        id: TransceiverId,
        kind: MediaStreamType,
        media: &CallMedia,
        handle: &Handle,
    ) -> DomRoot<RTCRtpTransceiver> {
        let sender = RTCRtpSender::new(cx, window, connection, id, kind, media, handle);
        let receiver = RTCRtpReceiver::new(cx, window, connection, id, kind, media, handle);
        let transceiver = Box::new(RTCRtpTransceiver {
            reflector_: Reflector::new(),
            connection: Dom::from_ref(connection),
            id,
            sender: Dom::from_ref(&*sender),
            receiver: Dom::from_ref(&*receiver),
        });
        reflect_dom_object(cx, transceiver, window)
    }

    pub(crate) fn id(&self) -> TransceiverId {
        self.id
    }

    pub(crate) fn sender(&self) -> &RTCRtpSender {
        &self.sender
    }

    pub(crate) fn receiver(&self) -> &RTCRtpReceiver {
        &self.receiver
    }
}

impl RTCRtpTransceiverMethods<crate::DomTypeHolder> for RTCRtpTransceiver {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-mid>
    fn GetMid(&self) -> Option<DOMString> {
        let peer = self.connection.peer();
        Some((&**peer.transceiver(self.id)?.mid.as_ref()?).into())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-sender>
    fn Sender(&self) -> DomRoot<RTCRtpSender> {
        DomRoot::from_ref(&self.sender)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-receiver>
    fn Receiver(&self) -> DomRoot<RTCRtpReceiver> {
        DomRoot::from_ref(&self.receiver)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-direction>
    fn Direction(&self) -> RTCRtpTransceiverDirection {
        match self.connection.peer().transceiver(self.id) {
            Some(known) if !known.stopping => shown(known.direction),
            _ => RTCRtpTransceiverDirection::Stopped,
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-direction>
    fn SetDirection(&self, direction: RTCRtpTransceiverDirection) -> ErrorResult {
        let is_stopping = self.Direction() == RTCRtpTransceiverDirection::Stopped;
        let Some(direction) = direction_of(direction).filter(|_| !is_stopping) else {
            return match is_stopping || self.connection.is_closed() {
                true => Err(Error::InvalidState(Some("The transceiver is stopped".to_owned()))),
                false => Err(Error::Type(c"Only stop() can stop a transceiver".to_owned())),
            };
        };
        self.connection.peer().set_direction(self.id, direction).map_err(error_of)?;
        self.connection.update_negotiation();
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-currentdirection>
    fn GetCurrentDirection(&self) -> Option<RTCRtpTransceiverDirection> {
        match self.connection.peer().transceiver(self.id) {
            Some(known) if !known.stopped => known.current_direction.map(shown),
            _ => Some(RTCRtpTransceiverDirection::Stopped),
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-stop>
    fn Stop(&self) -> ErrorResult {
        self.connection.peer().stop(self.id).map_err(error_of)?;
        self.sender.sender().set(None, &[]);
        self.receiver.receiver().end();
        self.connection.update_negotiation();
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtptransceiver-setcodecpreferences>
    fn SetCodecPreferences(&self, codecs: Vec<RTCRtpCodec>) -> ErrorResult {
        const NAMES: [CodecName; 8] = [
            CodecName::Opus,
            CodecName::Pcmu,
            CodecName::Pcma,
            CodecName::TelephoneEvent,
            CodecName::Vp8,
            CodecName::Vp9,
            CodecName::H264,
            CodecName::Av1,
        ];
        let mut chosen = Vec::new();
        for codec in codecs {
            let mime = codec.mimeType.to_string();
            let name = NAMES.into_iter().find(|name| {
                let known = format!("{}/{}", name.kind().as_str(), name.as_str());
                known.eq_ignore_ascii_case(&mime)
            });
            let Some(name) = name else {
                let message = format!("{mime} is not one of the codecs of getCapabilities()");
                return Err(Error::InvalidModification(Some(message)));
            };
            chosen.push(Codec {
                name,
                clock_rate: codec.clockRate,
                channels: codec.channels.map(|count| count.min(255) as u8),
                parameters: codec.sdpFmtpLine.map_or_else(String::new, |line| line.to_string()),
                encodes: true,
                decodes: true,
            });
        }
        self.connection.peer().set_codec_preferences(self.id, &chosen).map_err(error_of)
    }
}
