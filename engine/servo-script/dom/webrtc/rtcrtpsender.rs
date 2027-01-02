/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use sanderling_calls::{Encoding, Handle, Kind, TransceiverId, header_extensions};
use sanderling_media::call::{CallMedia, Sender, call_codecs};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_media::streams::MediaStreamType;

use crate::dom::bindings::codegen::Bindings::RTCRtpSenderBinding::{
    RTCDegradationPreference, RTCRtcpParameters, RTCRtpCapabilities, RTCRtpCodec,
    RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RTCRtpHeaderExtensionCapability, RTCRtpHeaderExtensionParameters, RTCRtpParameters,
    RTCRtpSendParameters, RTCRtpSenderMethods,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::pagecalls::error_of;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::rtcdtlstransport::RTCDtlsTransport;
use crate::dom::rtcdtmfsender::RTCDTMFSender;
use crate::dom::rtcpeerconnection::{RTCPeerConnection, Selector};
use crate::dom::window::Window;

pub(crate) fn kind_of(kind: MediaStreamType) -> Kind {
    match kind {
        MediaStreamType::Audio => Kind::Audio,
        MediaStreamType::Video => Kind::Video,
    }
}

fn codec(codec: &sanderling_calls::Codec) -> RTCRtpCodec {
    RTCRtpCodec {
        mimeType: codec.mime_type().into(),
        clockRate: codec.clock_rate,
        channels: codec.channels.map(u16::from),
        sdpFmtpLine: (!codec.parameters.is_empty()).then(|| codec.parameters.as_str().into()),
    }
}

pub(crate) fn capabilities(kind: &DOMString, sends: bool) -> Option<RTCRtpCapabilities> {
    let kind = match &*kind.to_string() {
        "audio" => Kind::Audio,
        "video" => Kind::Video,
        _ => return None,
    };
    let possible = call_codecs().iter().filter(|codec| {
        codec.kind() == kind && if sends { codec.encodes } else { codec.decodes }
    });
    Some(RTCRtpCapabilities {
        codecs: possible.map(codec).collect(),
        headerExtensions: header_extensions(kind)
            .map(|uri| RTCRtpHeaderExtensionCapability { uri: uri.into() })
            .collect(),
    })
}

/// What senders and receivers have in common in `getParameters()`.
pub(crate) fn parameters(
    extensions: Vec<(u8, &'static str)>,
    codecs: Vec<sanderling_calls::PayloadCodec>,
    name: Option<DOMString>,
) -> RTCRtpParameters {
    RTCRtpParameters {
        headerExtensions: extensions
            .into_iter()
            .map(|(id, uri)| RTCRtpHeaderExtensionParameters {
                uri: uri.into(),
                id: id.into(),
                encrypted: false,
            })
            .collect(),
        rtcp: RTCRtcpParameters { cname: name, reducedSize: Some(true) },
        codecs: codecs
            .into_iter()
            .map(|found| RTCRtpCodecParameters {
                parent: codec(&found.codec),
                payloadType: found.payload,
            })
            .collect(),
    }
}

pub(crate) fn encodings_of(encodings: &[RTCRtpEncodingParameters], kind: Kind) -> Vec<Encoding> {
    let is_video = kind == Kind::Video;
    let mut encodings: Vec<_> = encodings
        .iter()
        .map(|encoding| Encoding {
            rid: encoding.parent.rid.as_ref().map(|rid| rid.to_string()),
            active: encoding.active,
            max_bitrate: encoding.maxBitrate,
            max_framerate: encoding.maxFramerate.map(|rate| *rate).filter(|_| is_video),
            scale_down_by: encoding.scaleResolutionDownBy.map(|by| *by).filter(|_| is_video),
        })
        .collect();
    // The first is the smallest.
    if is_video && encodings.iter().all(|encoding| encoding.scale_down_by.is_none()) {
        let mut scale = 1.0;
        for encoding in encodings.iter_mut().rev() {
            encoding.scale_down_by = Some(scale);
            scale *= 2.0;
        }
    } else if is_video {
        for encoding in &mut encodings {
            encoding.scale_down_by.get_or_insert(1.0);
        }
    }
    encodings
}

#[dom_struct]
pub(crate) struct RTCRtpSender {
    reflector_: Reflector,
    connection: Dom<RTCPeerConnection>,
    #[no_trace]
    #[ignore_malloc_size_of = "is only a number"]
    id: TransceiverId,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-calls"]
    kind: Kind,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    sender: Sender,
    track: MutNullableDom<MediaStreamTrack>,
    dtmf: MutNullableDom<RTCDTMFSender>,
    /// `getParameters()` was called, and `setParameters()` can follow.
    transaction: RefCell<Option<String>>,
    preference: Cell<Option<RTCDegradationPreference>>,
}

impl RTCRtpSender {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        connection: &RTCPeerConnection,
        id: TransceiverId,
        kind: MediaStreamType,
        media: &CallMedia,
        handle: &Handle,
    ) -> DomRoot<RTCRtpSender> {
        let sender = Box::new(RTCRtpSender {
            reflector_: Reflector::new(),
            connection: Dom::from_ref(connection),
            id,
            kind: kind_of(kind),
            sender: media.sender(kind, handle),
            track: Default::default(),
            dtmf: Default::default(),
            transaction: Default::default(),
            preference: Cell::new(None),
        });
        let sender = reflect_dom_object(cx, sender, window);
        if sender.kind == Kind::Audio {
            let dtmf = RTCDTMFSender::new(cx, window, &sender);
            sender.dtmf.set(Some(&dtmf));
        }
        sender
    }

    pub(crate) fn connection(&self) -> &RTCPeerConnection {
        &self.connection
    }

    pub(crate) fn id(&self) -> TransceiverId {
        self.id
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    pub(crate) fn sender(&self) -> &Sender {
        &self.sender
    }

    pub(crate) fn track(&self) -> Option<DomRoot<MediaStreamTrack>> {
        self.track.get()
    }

    /// Only what is sent. The connection has to know it already.
    pub(crate) fn set_track(&self, track: Option<&MediaStreamTrack>) {
        self.track.set(track);
        self.sender.set_track(track.map(|track| track.stream_track().clone()));
    }

    fn change(&self, parameters: &RTCRtpSendParameters) -> Fallible<()> {
        if self.connection.is_stopped(self.id) {
            return Err(Error::InvalidState(Some("The transceiver is stopped".to_owned())));
        }
        let last = self.transaction.borrow_mut().take();
        let Some(last) = last else {
            let message = "getParameters() has to be called before";
            return Err(Error::InvalidState(Some(message.to_owned())));
        };
        if parameters.transactionId.as_ref().is_none_or(|id| *id != *last) {
            let message = "These are not the last parameters";
            return Err(Error::InvalidModification(Some(message.to_owned())));
        }
        for encoding in &parameters.encodings {
            if encoding.scaleResolutionDownBy.is_some_and(|by| *by < 1.0) && self.is_video() {
                return Err(Error::Range(c"scaleResolutionDownBy is less than 1".to_owned()));
            }
            if encoding.maxFramerate.is_some_and(|rate| *rate < 0.0) && self.is_video() {
                return Err(Error::Range(c"maxFramerate is less than 0".to_owned()));
            }
        }
        let encodings = encodings_of(&parameters.encodings, self.kind);
        self.connection.peer().set_encodings(self.id, &encodings).map_err(error_of)?;
        self.preference.set(parameters.degradationPreference);
        self.connection.update_media();
        Ok(())
    }

    fn is_video(&self) -> bool {
        self.kind == Kind::Video
    }
}

impl RTCRtpSenderMethods<crate::DomTypeHolder> for RTCRtpSender {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-track>
    fn GetTrack(&self) -> Option<DomRoot<MediaStreamTrack>> {
        self.track.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-transport>
    fn GetTransport(&self) -> Option<DomRoot<RTCDtlsTransport>> {
        self.connection.transport_of(self.id)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-dtmf>
    fn GetDtmf(&self) -> Option<DomRoot<RTCDTMFSender>> {
        self.dtmf.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-getcapabilities>
    fn GetCapabilities(_: &Window, kind: DOMString) -> Option<RTCRtpCapabilities> {
        capabilities(&kind, true)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-setparameters>
    fn SetParameters(
        &self,
        cx: &mut CurrentRealm,
        parameters: &RTCRtpSendParameters,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        match self.change(parameters) {
            Ok(()) => promise.resolve_native(cx, &()),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-getparameters>
    fn GetParameters(&self) -> RTCRtpSendParameters {
        let transaction = uuid::Uuid::new_v4().to_string();
        *self.transaction.borrow_mut() = Some(transaction.clone());
        let peer = self.connection.peer();
        let codecs = peer.sending(self.id).map_or_else(Vec::new, |sending| sending.codecs);
        let encodings = peer.transceiver(self.id).map(|transceiver| transceiver.encodings.clone());
        RTCRtpSendParameters {
            parent: parameters(peer.header_extensions(self.kind), codecs, None),
            transactionId: Some(transaction.into()),
            encodings: encodings
                .unwrap_or_default()
                .into_iter()
                .map(|encoding| RTCRtpEncodingParameters {
                    parent: RTCRtpCodingParameters { rid: encoding.rid.map(DOMString::from) },
                    active: encoding.active,
                    maxBitrate: encoding.max_bitrate,
                    maxFramerate: encoding.max_framerate.and_then(Finite::new),
                    scaleResolutionDownBy: match self.is_video() {
                        true => Finite::new(encoding.scale_down_by.unwrap_or(1.0)),
                        false => None,
                    },
                })
                .collect(),
            degradationPreference: self.preference.get(),
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-replacetrack>
    fn ReplaceTrack(
        &self,
        cx: &mut CurrentRealm,
        track: Option<&MediaStreamTrack>,
    ) -> RootedPromise {
        if track.is_some_and(|track| kind_of(track.ty()) != self.kind) {
            let promise = Promise::new_in_realm(cx);
            promise.reject_error(cx, Error::Type(c"The track is of the other kind".to_owned()));
            return promise;
        }
        self.connection.replace_track(cx, self, track)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-setstreams>
    fn SetStreams(&self, streams: &[&MediaStream]) -> Fallible<()> {
        let streams: Vec<_> = streams.iter().map(|stream| stream.id().to_owned()).collect();
        self.connection.peer().set_streams(self.id, &streams).map_err(error_of)?;
        self.connection.update_negotiation();
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpsender-getstats>
    fn GetStats(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.connection.statistics(cx, Selector::Sender(self.id))
    }
}
