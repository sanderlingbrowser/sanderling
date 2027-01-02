/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Mutex;
use std::time::Instant;

use dom_struct::dom_struct;
use embedder_traits::capture::CaptureSettings;
use js::context::JSContext;
use js::realm::CurrentRealm;
use sanderling_calls::{Handle, TransceiverId};
use sanderling_media::call::{CallMedia, Receiver};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_media::streams::MediaStreamType;

use crate::dom::bindings::codegen::Bindings::RTCRtpReceiverBinding::{
    RTCRtpContributingSource, RTCRtpReceiveParameters, RTCRtpReceiverMethods,
    RTCRtpSynchronizationSource,
};
use crate::dom::bindings::codegen::Bindings::RTCRtpSenderBinding::RTCRtpCapabilities;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::pagecalls::now;
use crate::dom::promise::RootedPromise;
use crate::dom::rtcdtlstransport::RTCDtlsTransport;
use crate::dom::rtcpeerconnection::{RTCPeerConnection, Selector};
use crate::dom::rtcrtpsender::{capabilities, kind_of, parameters};
use crate::dom::window::Window;

/// For how long somebody counts as speaking, in milliseconds.
const SOURCE_LIFE: f64 = 10_000.0;

#[dom_struct]
pub(crate) struct RTCRtpReceiver {
    reflector_: Reflector,
    connection: Dom<RTCPeerConnection>,
    #[no_trace]
    #[ignore_malloc_size_of = "is only a number"]
    id: TransceiverId,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    receiver: Receiver,
    track: Dom<MediaStreamTrack>,
    /// Those that the other side put the track into.
    streams: DomRefCell<Vec<Dom<MediaStream>>>,
}

impl RTCRtpReceiver {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        connection: &RTCPeerConnection,
        id: TransceiverId,
        kind: MediaStreamType,
        media: &CallMedia,
        handle: &Handle,
    ) -> DomRoot<RTCRtpReceiver> {
        let global = window.as_global_scope();
        let task_source = global.task_manager().networking_task_source().to_sendable();
        // The closure is called on different threads, but by one at a time.
        let page = Mutex::new((task_source, Trusted::new(window)));
        let number = connection.number();
        let (receiver, track) = media.receiver(kind, handle, move || {
            let page = page.lock().unwrap_or_else(|error| error.into_inner());
            let trusted = page.1.clone();
            page.0.queue(task!(call_media_came: move |cx| {
                let window = trusted.root();
                let connection = window.calls().find(number);
                let receiver = connection.and_then(|connection| connection.receiver(id));
                if let Some(receiver) = receiver {
                    receiver.track().set_muted(cx, false);
                }
            }));
        });
        let settings = CaptureSettings {
            label: format!("remote {}", kind_of(kind).as_str()),
            ..Default::default()
        };
        let track = MediaStreamTrack::new(cx, global, track, settings);
        track.start_muted();
        let receiver = Box::new(RTCRtpReceiver {
            reflector_: Reflector::new(),
            connection: Dom::from_ref(connection),
            id,
            receiver,
            track: Dom::from_ref(&*track),
            streams: Default::default(),
        });
        reflect_dom_object(cx, receiver, window)
    }

    pub(crate) fn receiver(&self) -> &Receiver {
        &self.receiver
    }

    pub(crate) fn track(&self) -> &MediaStreamTrack {
        &self.track
    }

    pub(crate) fn streams(&self) -> Vec<DomRoot<MediaStream>> {
        self.streams.borrow().iter().map(|stream| DomRoot::from_ref(&**stream)).collect()
    }

    pub(crate) fn set_streams(&self, streams: &[DomRoot<MediaStream>]) {
        *self.streams.borrow_mut() =
            streams.iter().map(|stream| Dom::from_ref(&**stream)).collect();
    }
}

impl RTCRtpReceiverMethods<crate::DomTypeHolder> for RTCRtpReceiver {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-track>
    fn Track(&self) -> DomRoot<MediaStreamTrack> {
        DomRoot::from_ref(&self.track)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-transport>
    fn GetTransport(&self) -> Option<DomRoot<RTCDtlsTransport>> {
        self.connection.transport_of(self.id)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-getcapabilities>
    fn GetCapabilities(_: &Window, kind: DOMString) -> Option<RTCRtpCapabilities> {
        capabilities(&kind, false)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-getparameters>
    fn GetParameters(&self) -> RTCRtpReceiveParameters {
        let peer = self.connection.peer();
        let extensions = peer.header_extensions(kind_of(self.track.ty()));
        RTCRtpReceiveParameters {
            parent: parameters(extensions, peer.receiving(self.id), None),
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-getcontributingsources>
    fn GetContributingSources(&self) -> Vec<RTCRtpContributingSource> {
        Vec::new()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-getsynchronizationsources>
    fn GetSynchronizationSources(&self) -> Vec<RTCRtpSynchronizationSource> {
        let Some((at, time, level)) = self.receiver.stats().last else {
            return Vec::new();
        };
        let ago = Instant::now().saturating_duration_since(at).as_secs_f64() * 1000.0;
        if ago > SOURCE_LIFE {
            return Vec::new();
        }
        // From -dBov, where -127 is silence.
        let level = level.map(|level| match level {
            ..=-127 => 0.0,
            level => 10f64.powf(f64::from(level.min(0)) / 20.0),
        });
        vec![RTCRtpSynchronizationSource {
            parent: RTCRtpContributingSource {
                timestamp: Finite::wrap(now() - ago),
                source: self.connection.remote_source(self.id).unwrap_or(0),
                audioLevel: level.and_then(Finite::new),
                rtpTimestamp: time as u32,
            },
        }]
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcrtpreceiver-getstats>
    fn GetStats(&self, cx: &mut CurrentRealm) -> RootedPromise {
        self.connection.statistics(cx, Selector::Receiver(self.id))
    }
}
