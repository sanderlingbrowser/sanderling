/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell, RefMut};
use std::collections::VecDeque;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleObject;
use sanderling_calls::{
    Change, ChannelId, ChannelOptions, Config, ConnectionState, Description, DtlsState, ErrorKind,
    Event as CallEvent, GatheringState, IceCandidate, IceServer, IceState, Kind, OfferOptions,
    Peer, Reliability, SdpType, Session, SignalingState, Stats, TransceiverId,
};
use sanderling_media::call::{CallMedia, call_codecs};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::streams::MediaStreamType;
use stylo_atoms::Atom;

use crate::dom::bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::MediaStreamTrackBinding::MediaStreamTrackMethods;
use crate::dom::bindings::codegen::Bindings::RTCDataChannelBinding::RTCDataChannelInit;
use crate::dom::bindings::codegen::Bindings::RTCDtlsTransportBinding::{
    RTCDtlsTransportMethods, RTCDtlsTransportState,
};
use crate::dom::bindings::codegen::Bindings::RTCErrorBinding::{RTCErrorDetailType, RTCErrorInit};
use crate::dom::bindings::codegen::Bindings::RTCIceCandidateBinding::{
    RTCIceCandidateInit, RTCIceCandidateMethods,
};
use crate::dom::bindings::codegen::Bindings::RTCIceTransportBinding::{
    RTCIceRole, RTCIceTransportMethods,
};
use crate::dom::bindings::codegen::Bindings::RTCPeerConnectionBinding::{
    RTCAnswerOptions, RTCBundlePolicy, RTCConfiguration, RTCIceConnectionState,
    RTCIceGatheringState, RTCIceServer, RTCIceTransportPolicy, RTCOfferOptions,
    RTCPeerConnectionErrorCallback, RTCPeerConnectionMethods, RTCPeerConnectionState,
    RTCRtcpMuxPolicy, RTCRtpTransceiverInit, RTCSessionDescriptionCallback, RTCSignalingState,
};
use crate::dom::bindings::codegen::Bindings::RTCPeerConnectionIceErrorEventBinding::RTCPeerConnectionIceErrorEventInit;
use crate::dom::bindings::codegen::Bindings::RTCSessionDescriptionBinding::{
    RTCLocalSessionDescriptionInit, RTCSdpType, RTCSessionDescriptionInit,
};
use crate::dom::bindings::codegen::Bindings::RTCTrackEventBinding::RTCTrackEventInit;
use crate::dom::bindings::codegen::Bindings::VoidFunctionBinding::VoidFunction;
use crate::dom::bindings::codegen::UnionTypes::{
    MediaStreamTrackOrString, RTCKeygenAlgorithmOrString, StringOrStringSequence,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible, create_dom_exception};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::domexception::DOMException;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediastream::MediaStream;
use crate::dom::mediastreamevent::MediaStreamEvent;
use crate::dom::mediastreamtrack::MediaStreamTrack;
use crate::dom::pagecalls::{error_of, now};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::rtccertificate::RTCCertificate;
use crate::dom::rtcdatachannel::RTCDataChannel;
use crate::dom::rtcdatachannelevent::RTCDataChannelEvent;
use crate::dom::rtcdtlstransport::RTCDtlsTransport;
use crate::dom::rtcerror::RTCError;
use crate::dom::rtcicecandidate::{RTCIceCandidate, read as read_candidate};
use crate::dom::rtcicecandidatepair::RTCIceCandidatePair;
use crate::dom::rtcpeerconnectioniceerrorevent::RTCPeerConnectionIceErrorEvent;
use crate::dom::rtcpeerconnectioniceevent::RTCPeerConnectionIceEvent;
use crate::dom::rtcrtpreceiver::RTCRtpReceiver;
use crate::dom::rtcrtpsender::{RTCRtpSender, encodings_of, kind_of};
use crate::dom::rtcrtptransceiver::{RTCRtpTransceiver, direction_of};
use crate::dom::rtcsctptransport::RTCSctpTransport;
use crate::dom::rtcsessiondescription::{RTCSessionDescription, sdp_type};
use crate::dom::rtcstatsreport::RTCStatsReport;
use crate::dom::rtctrackevent::RTCTrackEvent;
use crate::dom::statistics::{self, ChannelFacts, Facts, ReceiverFacts, SenderFacts, Wanted};
use crate::dom::bindings::trace::RootedTraceableBox;
use crate::dom::window::Window;
use crate::tasks::task_source::SendableTaskSource;

/// Whose statistics a page wants.
#[derive(Clone, Copy)]
pub(crate) enum Selector {
    All,
    Sender(TransceiverId),
    Receiver(TransceiverId),
}

/// The configuration as `getConfiguration()` shows it.
#[derive(Clone, JSTraceable, MallocSizeOf)]
struct Settings {
    #[no_trace]
    #[ignore_malloc_size_of = "is small"]
    servers: Vec<IceServer>,
    transport_policy: RTCIceTransportPolicy,
    bundle_policy: RTCBundlePolicy,
    pool_size: u8,
}

/// One of the operations that wait for each other ("operations chain").
#[derive(Clone)]
enum Step {
    Offer(OfferOptions),
    Answer,
    Local(Option<SdpType>, String),
    Remote(SdpType, String),
    Candidate(IceCandidate),
    ReplaceTrack(TransceiverId),
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Operation {
    #[no_trace]
    #[ignore_malloc_size_of = "does not wait long"]
    step: Step,
    /// For `replaceTrack()`.
    track: Option<Dom<MediaStreamTrack>>,
    reply: Reply,
}

/// How the page hears of the end of an operation. Old sites give functions.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Reply {
    Promise(TracedPromise),
    Callbacks {
        #[ignore_malloc_size_of = "Rc"]
        description: Option<TracedCallback<RTCSessionDescriptionCallback>>,
        #[ignore_malloc_size_of = "Rc"]
        nothing: Option<TracedCallback<VoidFunction>>,
        #[ignore_malloc_size_of = "Rc"]
        failure: TracedCallback<RTCPeerConnectionErrorCallback>,
    },
}

enum RootedReply {
    Promise(RootedPromise),
    Callbacks {
        description: Option<RootedCallback<RTCSessionDescriptionCallback>>,
        nothing: Option<RootedCallback<VoidFunction>>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    },
}

/// What a step ends with. The connection may close in the middle of it: then nobody hears of it.
enum Outcome {
    Description(SdpType, String),
    Nothing,
    Closed,
}

#[dom_struct]
pub(crate) struct RTCPeerConnection {
    eventtarget: EventTarget,
    number: u64,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-calls"]
    peer: RefCell<Peer>,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-media"]
    media: CallMedia,
    settings: DomRefCell<Settings>,
    certificates: Vec<Dom<RTCCertificate>>,
    closed: Cell<bool>,

    operations: DomRefCell<VecDeque<Operation>>,
    is_operating: Cell<bool>,
    negotiation_needed: Cell<bool>,
    update_when_done: Cell<bool>,

    gathering_state: Cell<RTCIceGatheringState>,
    ice_state: Cell<RTCIceConnectionState>,
    connection_state: Cell<RTCPeerConnectionState>,
    signaling_state: Cell<RTCSignalingState>,

    transceivers: DomRefCell<Vec<Dom<RTCRtpTransceiver>>>,
    channels: DomRefCell<Vec<Dom<RTCDataChannel>>>,
    remote_streams: DomRefCell<Vec<Dom<MediaStream>>>,
    /// Only those of `addStream()`.
    local_streams: DomRefCell<Vec<Dom<MediaStream>>>,

    dtls: Dom<RTCDtlsTransport>,
    sctp: MutNullableDom<RTCSctpTransport>,
    current_local: MutNullableDom<RTCSessionDescription>,
    pending_local: MutNullableDom<RTCSessionDescription>,
    current_remote: MutNullableDom<RTCSessionDescription>,
    pending_remote: MutNullableDom<RTCSessionDescription>,
}

fn read_servers(servers: &[RTCIceServer]) -> Vec<IceServer> {
    let string = |text: &Option<DOMString>| text.as_ref().map(|text| text.to_string());
    let servers = servers.iter().map(|server| IceServer {
        urls: match &server.urls {
            StringOrStringSequence::String(url) => vec![url.to_string()],
            StringOrStringSequence::StringSequence(urls) => {
                urls.iter().map(|url| url.to_string()).collect()
            },
        },
        username: string(&server.username),
        credential: string(&server.credential),
    });
    servers.collect()
}

fn read_settings(configuration: &RTCConfiguration) -> Settings {
    Settings {
        servers: read_servers(&configuration.iceServers),
        transport_policy: configuration.iceTransportPolicy,
        bundle_policy: configuration.bundlePolicy,
        pool_size: configuration.iceCandidatePoolSize,
    }
}

fn closed_error() -> Error {
    Error::InvalidState(Some("The connection is closed".to_owned()))
}

fn shown_type(kind: SdpType) -> RTCSdpType {
    match kind {
        SdpType::Offer => RTCSdpType::Offer,
        SdpType::Pranswer => RTCSdpType::Pranswer,
        SdpType::Answer => RTCSdpType::Answer,
        SdpType::Rollback => RTCSdpType::Rollback,
    }
}

impl RTCPeerConnection {
    fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        configuration: &RTCConfiguration,
    ) -> Fallible<DomRoot<RTCPeerConnection>> {
        let settings = read_settings(configuration);
        let certificates = &configuration.certificates;
        let config = Config {
            servers: settings.servers.clone(),
            only_relays: settings.transport_policy == RTCIceTransportPolicy::Relay,
            codecs: call_codecs().to_vec(),
            certificate: certificates.first().map(|first| first.certificate().clone()),
        };
        if certificates.iter().any(|certificate| certificate.certificate().has_expired()) {
            return Err(Error::InvalidAccess(Some("A certificate has expired".to_owned())));
        }
        let media = CallMedia::default();
        let (number, peer) = window.calls().peer(window, &config, &media)?;
        let dtls = RTCDtlsTransport::new(cx, window);
        let connection = Box::new(RTCPeerConnection {
            eventtarget: EventTarget::new_inherited(),
            number,
            peer: RefCell::new(peer),
            media,
            settings: DomRefCell::new(settings),
            certificates: certificates.iter().map(|one| Dom::from_ref(&**one)).collect(),
            closed: Cell::new(false),
            operations: Default::default(),
            is_operating: Cell::new(false),
            negotiation_needed: Cell::new(false),
            update_when_done: Cell::new(false),
            gathering_state: Cell::new(RTCIceGatheringState::New),
            ice_state: Cell::new(RTCIceConnectionState::New),
            connection_state: Cell::new(RTCPeerConnectionState::New),
            signaling_state: Cell::new(RTCSignalingState::Stable),
            transceivers: Default::default(),
            channels: Default::default(),
            remote_streams: Default::default(),
            local_streams: Default::default(),
            dtls: Dom::from_ref(&*dtls),
            sctp: Default::default(),
            current_local: Default::default(),
            pending_local: Default::default(),
            current_remote: Default::default(),
            pending_remote: Default::default(),
        });
        Ok(reflect_dom_object_with_proto(cx, connection, window, proto))
    }

    pub(crate) fn number(&self) -> u64 {
        self.number
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.connection_state.get() == RTCPeerConnectionState::Connected
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// Not to be held while the page can do something.
    pub(crate) fn peer(&self) -> RefMut<'_, Peer> {
        self.peer.borrow_mut()
    }

    fn task_source(&self) -> SendableTaskSource {
        self.global().task_manager().networking_task_source().to_sendable()
    }

    fn fire(&self, cx: &mut JSContext, name: Atom) {
        self.upcast::<EventTarget>().fire_event(cx, name);
    }

    // Operations.

    /// Returns the promise for the page, and does the step when all before it are done.
    fn chain(
        &self,
        cx: &mut CurrentRealm,
        step: Step,
        track: Option<&MediaStreamTrack>,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if self.closed.get() {
            promise.reject_error(cx, closed_error());
            return promise;
        }
        self.push(Operation {
            step,
            track: track.map(Dom::from_ref),
            reply: Reply::Promise(promise.to_traced()),
        });
        promise
    }

    /// For old sites: they get a promise too, but it says nothing.
    fn chain_with_callbacks(
        &self,
        cx: &mut CurrentRealm,
        step: Step,
        description: Option<RootedCallback<RTCSessionDescriptionCallback>>,
        nothing: Option<RootedCallback<VoidFunction>>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    ) -> RootedPromise {
        self.push(Operation {
            step,
            track: None,
            reply: Reply::Callbacks {
                description: description.map(|callback| callback.to_traced()),
                nothing: nothing.map(|callback| callback.to_traced()),
                failure: failure.to_traced(),
            },
        });
        let promise = Promise::new_in_realm(cx);
        promise.resolve_native(cx, &());
        promise
    }

    fn push(&self, operation: Operation) {
        let is_first = !self.has_operations();
        self.operations.borrow_mut().push_back(operation);
        if is_first {
            self.operate_soon();
        }
    }

    fn has_operations(&self) -> bool {
        self.is_operating.get() || !self.operations.borrow().is_empty()
    }

    fn operate_soon(&self) {
        let this = Trusted::new(self);
        self.task_source().queue(task!(call_operation: move |cx| {
            this.root().operate(cx);
        }));
    }

    fn operate(&self, cx: &mut JSContext) {
        // One at a time, also if the page does something in the middle of it.
        if self.is_operating.get() {
            return;
        }
        let (step, track, reply) = {
            let operations = self.operations.borrow();
            let Some(first) = operations.front() else {
                return;
            };
            let reply = match &first.reply {
                Reply::Promise(promise) => RootedReply::Promise(promise.root(cx)),
                Reply::Callbacks { description, nothing, failure } => RootedReply::Callbacks {
                    description: description.as_ref().map(|callback| callback.root(cx)),
                    nothing: nothing.as_ref().map(|callback| callback.root(cx)),
                    failure: failure.root(cx),
                },
            };
            let track = first.track.as_deref().map(DomRoot::from_ref);
            (first.step.clone(), track, reply)
        };
        self.is_operating.set(true);
        self.operations.borrow_mut().pop_front();
        let outcome = match self.closed.get() {
            true if matches!(reply, RootedReply::Callbacks { .. }) => Err(sanderling_calls::Error {
                kind: ErrorKind::InvalidState,
                message: "The connection is closed".to_owned(),
            }),
            true => Ok(Outcome::Closed),
            false => self.take_step(cx, step, track.as_deref()),
        };
        match outcome {
            Ok(Outcome::Closed) => {},
            Ok(outcome) => self.succeed(cx, reply, outcome),
            Err(error) => self.fail(cx, &reply, error),
        }
        self.is_operating.set(false);
        if !self.operations.borrow().is_empty() {
            self.operate_soon();
        } else if self.update_when_done.take() {
            self.update_negotiation();
        }
    }

    fn succeed(&self, cx: &mut JSContext, reply: RootedReply, outcome: Outcome) {
        let description = match outcome {
            Outcome::Description(kind, sdp) => {
                Some(RTCSessionDescriptionInit { type_: shown_type(kind), sdp: sdp.into() })
            },
            _ => None,
        };
        match (reply, description) {
            (RootedReply::Promise(promise), Some(description)) => {
                promise.resolve_native(cx, &description);
            },
            (RootedReply::Promise(promise), None) => promise.resolve_native(cx, &()),
            (RootedReply::Callbacks { description: callback, .. }, Some(description)) => {
                if let Some(callback) = callback {
                    _ = callback.Call__(cx, &description, ExceptionHandling::Report);
                }
            },
            (RootedReply::Callbacks { nothing, .. }, None) => {
                if let Some(callback) = nothing {
                    _ = callback.Call__(cx, ExceptionHandling::Report);
                }
            },
        }
    }

    fn fail(&self, cx: &mut JSContext, reply: &RootedReply, error: sanderling_calls::Error) {
        let global = self.global();
        let exception = match error.kind {
            ErrorKind::SdpSyntax { line } => {
                let init = RTCErrorInit {
                    errorDetail: RTCErrorDetailType::Sdp_syntax_error,
                    httpRequestStatusCode: None,
                    receivedAlert: None,
                    sctpCauseCode: None,
                    sdpLineNumber: i32::try_from(line).ok(),
                    sentAlert: None,
                };
                let error = RTCError::new(cx, global.as_window(), &init, error.message.into());
                DomRoot::upcast::<DOMException>(error)
            },
            _ => {
                let error = error_of(error);
                match reply {
                    RootedReply::Promise(promise) => {
                        promise.reject_error(cx, error);
                        return;
                    },
                    // These want an object, and there is none for a `TypeError`.
                    _ => match create_dom_exception(cx, &global, error) {
                        Ok(exception) => exception,
                        Err(_) => {
                            let error = Error::Operation(None);
                            match create_dom_exception(cx, &global, error) {
                                Ok(exception) => exception,
                                Err(_) => return,
                            }
                        },
                    },
                }
            },
        };
        match reply {
            RootedReply::Promise(promise) => promise.reject_native(cx, &exception),
            RootedReply::Callbacks { failure, .. } => {
                _ = failure.Call__(cx, &exception, ExceptionHandling::Report);
            },
        }
    }

    fn take_step(
        &self,
        cx: &mut JSContext,
        step: Step,
        track: Option<&MediaStreamTrack>,
    ) -> Result<Outcome, sanderling_calls::Error> {
        match step {
            Step::Offer(options) => {
                let sdp = self.peer().create_offer(options)?;
                // Old options can make transceivers.
                self.make_transceivers(cx);
                Ok(Outcome::Description(SdpType::Offer, sdp))
            },
            Step::Answer => {
                let sdp = self.peer().create_answer()?;
                Ok(Outcome::Description(SdpType::Answer, sdp))
            },
            Step::Local(kind, sdp) => {
                let changes = self.peer().set_local(kind, &sdp)?;
                self.keep();
                Ok(self.apply(cx, changes))
            },
            Step::Remote(kind, sdp) => {
                let changes = self.peer().set_remote(kind, &sdp)?;
                self.keep();
                Ok(self.apply(cx, changes))
            },
            Step::Candidate(candidate) => {
                self.peer().add_candidate(Some(&candidate))?;
                if !candidate.candidate.is_empty() {
                    let global = self.global();
                    let candidate = RTCIceCandidate::new(cx, global.as_window(), None, candidate);
                    self.dtls.ice().add_candidate(false, &candidate);
                }
                Ok(Outcome::Nothing)
            },
            Step::ReplaceTrack(id) => {
                let name = track.map(|track| track.Id().to_string());
                self.peer().replace_track(id, name.as_deref())?;
                if let Some(transceiver) = self.transceiver(id) {
                    transceiver.sender().set_track(track);
                }
                Ok(Outcome::Nothing)
            },
        }
    }

    /// From now on it goes on by itself, and the page may forget it.
    fn keep(&self) {
        self.global().as_window().calls().keep(self);
    }

    pub(crate) fn replace_track(
        &self,
        cx: &mut CurrentRealm,
        sender: &RTCRtpSender,
        track: Option<&MediaStreamTrack>,
    ) -> RootedPromise {
        self.chain(cx, Step::ReplaceTrack(sender.id()), track)
    }

    // Descriptions.

    /// Tells the page all that a description has changed, in the order of the specification.
    fn apply(&self, cx: &mut JSContext, changes: Vec<Change>) -> Outcome {
        let global = self.global();
        let window = global.as_window();
        self.describe(cx);
        self.make_transceivers(cx);
        self.update_media();

        // The page finds everything as it is in the end, whatever event comes first.
        let mut came = Vec::new();
        let mut muted = Vec::new();
        let mut went = Vec::new();
        let mut added = Vec::new();
        let mut new_streams = Vec::new();
        for change in &changes {
            let (id, names, is_new) = match change {
                Change::SignalingState(state) => {
                    self.set_signaling_state(*state);
                    continue;
                },
                Change::TransceiverAdded(_) => continue,
                Change::TransceiverRemoved(id) | Change::TransceiverStopped(id) => {
                    (*id, &[][..], false)
                },
                Change::TrackRemoved(id) => (*id, &[][..], false),
                Change::TrackAdded { transceiver, streams } => {
                    (*transceiver, streams.as_slice(), true)
                },
                Change::StreamsChanged { transceiver, streams } => {
                    (*transceiver, streams.as_slice(), false)
                },
            };
            let Some(receiver) = self.receiver(id) else {
                continue;
            };
            let before = receiver.streams();
            let after: Vec<_> = names
                .iter()
                .map(|name| self.stream(cx, window, name, &mut new_streams))
                .collect();
            for stream in before.iter().filter(|stream| !has(&after, stream)) {
                went.push((stream.clone(), DomRoot::from_ref(receiver.track())));
            }
            for stream in after.iter().filter(|stream| !has(&before, stream)) {
                added.push((stream.clone(), DomRoot::from_ref(receiver.track())));
            }
            receiver.set_streams(&after);
            if is_new {
                came.push((id, after));
            }
            if matches!(change, Change::TrackRemoved(_)) {
                muted.push(receiver);
            }
        }
        self.update_media();

        if changes.iter().any(|change| matches!(change, Change::SignalingState(_))) {
            self.fire(cx, atom!("signalingstatechange"));
        }
        if self.closed.get() {
            return Outcome::Closed;
        }
        for change in &changes {
            if let Change::TransceiverRemoved(id) | Change::TransceiverStopped(id) = change &&
                let Some(transceiver) = self.transceiver(*id)
            {
                transceiver.sender().sender().set(None, &[]);
                transceiver.receiver().receiver().end();
            }
        }
        self.forget_transceivers(&changes);
        for receiver in muted {
            receiver.track().set_muted(cx, true);
        }
        for (stream, track) in &went {
            stream.track_went(cx, track);
        }
        for (stream, track) in &added {
            stream.track_came(cx, track);
        }
        for stream in &new_streams {
            self.tell_of_stream(cx, window, atom!("addstream"), stream);
        }
        for (id, streams) in came {
            if self.closed.get() {
                return Outcome::Closed;
            }
            let Some(transceiver) = self.transceiver(id) else {
                continue;
            };
            let mut parent = EventInit::empty();
            parent.bubbles = false;
            let receiver = transceiver.receiver();
            // What it has here is rooted above.
            let init = RTCTrackEventInit {
                parent,
                receiver: Dom::from_ref(receiver),
                streams: streams.iter().map(|stream| Dom::from_ref(&**stream)).collect(),
                track: Dom::from_ref(receiver.track()),
                transceiver: Dom::from_ref(&*transceiver),
            };
            let event = RTCTrackEvent::new(cx, window, None, atom!("track"), &init);
            event.upcast::<Event>().fire(cx, self.upcast());
        }
        let empty: Vec<_> = {
            let mut streams = self.remote_streams.borrow_mut();
            let is_empty = |stream: &Dom<MediaStream>| stream.get_tracks().is_empty();
            let empty = streams.iter().filter(|stream| is_empty(stream));
            let empty = empty.map(|stream| DomRoot::from_ref(&**stream)).collect();
            streams.retain(|stream| !is_empty(stream));
            empty
        };
        for stream in &empty {
            self.tell_of_stream(cx, window, atom!("removestream"), stream);
        }

        if self.closed.get() {
            return Outcome::Closed;
        }
        if self.peer().state == SignalingState::Stable {
            self.negotiation_needed.set(false);
            self.update_negotiation();
        }
        Outcome::Nothing
    }

    fn tell_of_stream(&self, cx: &mut JSContext, window: &Window, name: Atom, stream: &MediaStream) {
        let event = MediaStreamEvent::new(cx, window, None, name, Some(stream));
        event.upcast::<Event>().fire(cx, self.upcast());
    }

    /// One of the other side, by its name.
    fn stream(
        &self,
        cx: &mut JSContext,
        window: &Window,
        name: &str,
        new: &mut Vec<DomRoot<MediaStream>>,
    ) -> DomRoot<MediaStream> {
        let known = {
            let streams = self.remote_streams.borrow();
            let known = streams.iter().find(|stream| stream.id() == name);
            known.map(|stream| DomRoot::from_ref(&**stream))
        };
        known.unwrap_or_else(|| {
            let stream =
                MediaStream::new_with_id(cx, window.as_global_scope(), name.to_owned());
            self.remote_streams.borrow_mut().push(Dom::from_ref(&*stream));
            new.push(stream.clone());
            stream
        })
    }

    /// What the transports show of the descriptions.
    fn describe(&self, cx: &mut JSContext) {
        let peer = self.peer();
        let local = peer.local_description(true).or_else(|| peer.local_description(false));
        let remote = peer.remote_description(true).or_else(|| peer.remote_description(false));
        let largest = Session::largest_message(&peer);
        drop(peer);
        let ice = self.dtls.ice();
        if ice.role() == RTCIceRole::Unknown {
            let is_offer = |description: &Option<Description>| {
                description.as_ref().is_some_and(|known| known.kind == SdpType::Offer)
            };
            if is_offer(&local) {
                ice.set_role(true);
            } else if is_offer(&remote) {
                ice.set_role(false);
            }
        }
        if let Some(local) = &local {
            ice.described(true, &local.sdp);
        }
        if let Some(remote) = &remote {
            ice.described(false, &remote.sdp);
        }
        if let Some(size) = largest {
            let sctp = self.sctp.get().unwrap_or_else(|| {
                let global = self.global();
                let sctp = RTCSctpTransport::new(cx, global.as_window(), &self.dtls);
                self.sctp.set(Some(&sctp));
                sctp
            });
            sctp.set_largest_message(size);
            if self.dtls.State() == RTCDtlsTransportState::Connected {
                sctp.connected(cx);
            }
        }
    }

    fn set_signaling_state(&self, state: SignalingState) {
        self.signaling_state.set(match state {
            SignalingState::Stable => RTCSignalingState::Stable,
            SignalingState::HaveLocalOffer => RTCSignalingState::Have_local_offer,
            SignalingState::HaveRemoteOffer => RTCSignalingState::Have_remote_offer,
            SignalingState::HaveLocalPranswer => RTCSignalingState::Have_local_pranswer,
            SignalingState::HaveRemotePranswer => RTCSignalingState::Have_remote_pranswer,
            SignalingState::Closed => RTCSignalingState::Closed,
        });
    }

    /// The same object as long as it says the same.
    fn description(
        &self,
        cx: &mut JSContext,
        known: &MutNullableDom<RTCSessionDescription>,
        description: Option<Description>,
    ) -> Option<DomRoot<RTCSessionDescription>> {
        let Some(description) = description else {
            known.set(None);
            return None;
        };
        let kind = shown_type(description.kind);
        if let Some(known) = known.get().filter(|known| known.is(kind, &description.sdp)) {
            return Some(known);
        }
        let global = self.global();
        let made = RTCSessionDescription::new(cx, global.as_window(), None, kind, description.sdp);
        known.set(Some(&made));
        Some(made)
    }

    // Negotiation.

    /// <https://w3c.github.io/webrtc-pc/#dfn-update-the-negotiation-needed-flag>
    pub(crate) fn update_negotiation(&self) {
        if self.closed.get() {
            return;
        }
        if self.has_operations() {
            self.update_when_done.set(true);
            return;
        }
        let this = Trusted::new(self);
        self.task_source().queue(task!(call_negotiation: move |cx| {
            let this = this.root();
            if this.closed.get() {
                return;
            }
            if this.has_operations() {
                this.update_when_done.set(true);
                return;
            }
            let (state, is_needed) = {
                let peer = this.peer();
                (peer.state, peer.needs_negotiation())
            };
            if state != SignalingState::Stable {
                return;
            }
            if !is_needed {
                this.negotiation_needed.set(false);
            } else if !this.negotiation_needed.replace(true) {
                this.fire(cx, atom!("negotiationneeded"));
            }
        }));
    }

    // Transceivers.

    /// Makes the objects for all that the connection has.
    fn make_transceivers(&self, cx: &mut JSContext) {
        let (known, handle): (Vec<_>, _) = {
            let peer = self.peer();
            let known = peer.transceivers().map(|known| (known.id, known.kind));
            (known.collect(), peer.handle().clone())
        };
        let global = self.global();
        for (id, kind) in known {
            if self.transceiver(id).is_none() {
                let kind = match kind {
                    Kind::Audio => MediaStreamType::Audio,
                    Kind::Video => MediaStreamType::Video,
                };
                let window = global.as_window();
                let made =
                    RTCRtpTransceiver::new(cx, window, self, id, kind, &self.media, &handle);
                self.transceivers.borrow_mut().push(Dom::from_ref(&*made));
            }
        }
    }

    fn forget_transceivers(&self, changes: &[Change]) {
        let removed = |id| changes.iter().any(|change| *change == Change::TransceiverRemoved(id));
        let peer = self.peer();
        let known: Vec<_> = peer.transceivers().map(|known| known.id).collect();
        drop(peer);
        self.transceivers.borrow_mut().retain(|transceiver| {
            known.contains(&transceiver.id()) && !removed(transceiver.id())
        });
    }

    /// The objects in the order of their creation.
    fn all_transceivers(&self) -> Vec<DomRoot<RTCRtpTransceiver>> {
        self.transceivers.borrow().iter().map(|one| DomRoot::from_ref(&**one)).collect()
    }

    /// Those that have not stopped.
    fn open_transceivers(&self) -> Vec<DomRoot<RTCRtpTransceiver>> {
        let mut transceivers = self.all_transceivers();
        transceivers.retain(|transceiver| !self.is_stopped(transceiver.id()));
        transceivers
    }

    fn transceiver(&self, id: TransceiverId) -> Option<DomRoot<RTCRtpTransceiver>> {
        let transceivers = self.transceivers.borrow();
        let found = transceivers.iter().find(|transceiver| transceiver.id() == id)?;
        Some(DomRoot::from_ref(&**found))
    }

    pub(crate) fn receiver(&self, id: TransceiverId) -> Option<DomRoot<RTCRtpReceiver>> {
        self.transceiver(id).map(|transceiver| DomRoot::from_ref(transceiver.receiver()))
    }

    pub(crate) fn is_stopped(&self, id: TransceiverId) -> bool {
        self.closed.get() || self.peer().transceiver(id).is_none_or(|known| known.stopped)
    }

    /// Once both sides know the section.
    pub(crate) fn transport_of(&self, id: TransceiverId) -> Option<DomRoot<RTCDtlsTransport>> {
        let peer = self.peer();
        let has_section = peer.transceiver(id).is_some_and(|known| known.mid.is_some());
        (has_section && self.dtls.ice().role() != RTCIceRole::Unknown)
            .then(|| DomRoot::from_ref(&*self.dtls))
    }

    /// The number of the first stream of packets that the other side has named for this.
    pub(crate) fn remote_source(&self, id: TransceiverId) -> Option<u32> {
        let peer = self.peer();
        let mid = peer.transceiver(id)?.mid.clone()?;
        let description = peer.remote_description(true).or_else(|| peer.remote_description(false))?;
        let line = format!("a=mid:{mid}");
        let mut sections = description.sdp.split("\r\nm=");
        let section = sections.find(|section| section.lines().any(|known| known == line))?;
        let source = section.lines().find_map(|line| line.strip_prefix("a=ssrc:"))?;
        source.split(' ').next()?.parse().ok()
    }

    /// Tells the encoders and decoders what was agreed, and what the page wants.
    pub(crate) fn update_media(&self) {
        if self.closed.get() {
            return;
        }
        let transceivers = self.all_transceivers();
        let peer = self.peer();
        for transceiver in transceivers {
            let Some(known) = peer.transceiver(transceiver.id()) else {
                continue;
            };
            let sending = peer.sending(known.id).filter(|_| !known.stopping);
            transceiver.sender().sender().set(sending, &known.encodings);
            let receives = !known.stopping &&
                known.current_direction.is_some_and(|direction| direction.receives());
            self.media.set_receiver(
                transceiver.receiver().receiver(),
                known.mid.clone().filter(|_| receives),
                known.remote_streams.first().map(String::as_str),
            );
        }
    }

    fn add(
        &self,
        cx: &mut JSContext,
        id: TransceiverId,
        track: Option<&MediaStreamTrack>,
    ) -> Fallible<DomRoot<RTCRtpTransceiver>> {
        self.make_transceivers(cx);
        let transceiver = self.transceiver(id).ok_or(Error::Operation(None))?;
        if let Some(track) = track {
            transceiver.sender().set_track(Some(track));
        }
        self.update_media();
        self.update_negotiation();
        Ok(transceiver)
    }

    fn add_track(
        &self,
        cx: &mut JSContext,
        track: &MediaStreamTrack,
        streams: Vec<String>,
    ) -> Fallible<DomRoot<RTCRtpSender>> {
        let name = track.Id().to_string();
        let id = self.peer().add_track(kind_of(track.ty()), &name, &streams).map_err(error_of)?;
        let transceiver = self.add(cx, id, Some(track))?;
        Ok(DomRoot::from_ref(transceiver.sender()))
    }

    // What happens in the network.

    /// Only called in tasks.
    pub(crate) fn heard(&self, cx: &mut JSContext, event: CallEvent) {
        if self.closed.get() {
            return;
        }
        let global = self.global();
        let window = global.as_window();
        match event {
            CallEvent::IceCandidate(Some(candidate)) => {
                let candidate = RTCIceCandidate::new(cx, window, None, candidate);
                self.dtls.ice().add_candidate(true, &candidate);
                self.tell_candidate(cx, window, Some(&candidate));
            },
            // `Complete` follows, and then the event without a candidate.
            CallEvent::IceCandidate(None) => {},
            CallEvent::IceCandidateError { url, code, text } => {
                let init = RTCPeerConnectionIceErrorEventInit {
                    parent: EventInit::empty(),
                    address: None,
                    port: None,
                    url: url.into(),
                    errorCode: code,
                    errorText: USVString(text),
                };
                let name = atom!("icecandidateerror");
                let event = RTCPeerConnectionIceErrorEvent::new(cx, window, None, name, &init);
                event.upcast::<Event>().fire(cx, self.upcast());
            },
            CallEvent::Gathering(state) => {
                let shown = match state {
                    GatheringState::New => RTCIceGatheringState::New,
                    GatheringState::Gathering => RTCIceGatheringState::Gathering,
                    GatheringState::Complete => RTCIceGatheringState::Complete,
                };
                let is_new = self.gathering_state.replace(shown) != shown;
                self.dtls.ice().set_gathering(cx, state);
                if is_new {
                    self.fire(cx, atom!("icegatheringstatechange"));
                }
                if state == GatheringState::Complete && !self.closed.get() {
                    self.tell_candidate(cx, window, None);
                }
            },
            CallEvent::Ice(state) => {
                let shown = match state {
                    IceState::New => RTCIceConnectionState::New,
                    IceState::Checking => RTCIceConnectionState::Checking,
                    IceState::Connected => RTCIceConnectionState::Connected,
                    IceState::Completed => RTCIceConnectionState::Completed,
                    IceState::Disconnected => RTCIceConnectionState::Disconnected,
                    IceState::Failed => RTCIceConnectionState::Failed,
                    IceState::Closed => RTCIceConnectionState::Closed,
                };
                let is_new = self.ice_state.replace(shown) != shown;
                self.dtls.ice().set_state(cx, state);
                if is_new {
                    self.fire(cx, atom!("iceconnectionstatechange"));
                }
            },
            CallEvent::Pair => self.look_for_pair(),
            CallEvent::Dtls(state) => {
                self.dtls.heard(cx, state);
                if state == DtlsState::Connected &&
                    let Some(sctp) = self.sctp.get()
                {
                    sctp.connected(cx);
                }
            },
            CallEvent::Connection(state) => {
                let shown = match state {
                    ConnectionState::New => RTCPeerConnectionState::New,
                    ConnectionState::Connecting => RTCPeerConnectionState::Connecting,
                    ConnectionState::Connected => RTCPeerConnectionState::Connected,
                    ConnectionState::Disconnected => RTCPeerConnectionState::Disconnected,
                    ConnectionState::Failed => RTCPeerConnectionState::Failed,
                    ConnectionState::Closed => RTCPeerConnectionState::Closed,
                };
                if self.connection_state.replace(shown) != shown {
                    self.fire(cx, atom!("connectionstatechange"));
                }
            },
            CallEvent::ChannelOpen { channel, id, options: Some(options) } => {
                let made = RTCDataChannel::new(cx, window, self, channel, options);
                made.came(id);
                self.channels.borrow_mut().push(Dom::from_ref(&*made));
                let name = atom!("datachannel");
                let event = RTCDataChannelEvent::new(cx, window, name, false, false, &made);
                event.upcast::<Event>().fire(cx, self.upcast());
                made.opened(cx, id);
            },
            CallEvent::ChannelOpen { channel, id, options: None } => {
                if let Some(channel) = self.channel(channel) {
                    channel.opened(cx, id);
                }
            },
            CallEvent::ChannelMessage { channel, binary, data } => {
                if let Some(channel) = self.channel(channel) {
                    channel.received(cx, binary, data);
                }
            },
            CallEvent::ChannelSent { channel, bytes } => {
                if let Some(channel) = self.channel(channel) {
                    channel.sent(cx, bytes);
                }
            },
            CallEvent::ChannelClosed { channel, error } => {
                self.peer().forget_channel(channel);
                let known = self.channel(channel);
                self.channels.borrow_mut().retain(|other| other.channel() != channel);
                if let Some(channel) = known {
                    channel.closed(cx, error);
                }
            },
            // The timer of the sender counts. The rest is for the codecs.
            CallEvent::ToneSent { .. } |
            CallEvent::Media(_) |
            CallEvent::KeyFrameWanted { .. } |
            CallEvent::Bitrate(_) |
            CallEvent::Closed => {},
        }
    }

    fn tell_candidate(
        &self,
        cx: &mut JSContext,
        window: &Window,
        candidate: Option<&RTCIceCandidate>,
    ) {
        let name = atom!("icecandidate");
        let event = RTCPeerConnectionIceEvent::new(cx, window, name, candidate, None, true);
        event.upcast::<Event>().fire(cx, self.upcast());
    }

    fn channel(&self, channel: ChannelId) -> Option<DomRoot<RTCDataChannel>> {
        let channels = self.channels.borrow();
        let found = channels.iter().find(|known| known.channel() == channel)?;
        Some(DomRoot::from_ref(&**found))
    }

    /// For `getSelectedCandidatePair()`.
    fn look_for_pair(&self) {
        let this = Trusted::new(self);
        let task_source = self.task_source();
        let handle = self.peer().handle().clone();
        handle.stats(move |stats| {
            task_source.queue(task!(call_pair: move |cx| {
                let this = this.root();
                if !this.closed.get() {
                    this.found_pair(cx, &stats);
                }
            }));
        });
    }

    fn found_pair(&self, cx: &mut JSContext, stats: &Stats) {
        let Some(pair) = &stats.pair else { return };
        let of = |list: &[sanderling_calls::CandidateStats], index: Option<usize>| {
            let known = list.get(index?)?;
            let address = known.address.as_deref().unwrap_or("0.0.0.0");
            let (priority, port, kind) = (known.priority, known.port, known.kind);
            Some(IceCandidate {
                candidate: format!("candidate:0 1 udp {priority} {address} {port} typ {kind}"),
                mid: None,
                line: Some(0),
                username_fragment: None,
            })
        };
        let local = of(&stats.local_candidates, pair.local);
        let remote = of(&stats.remote_candidates, pair.remote);
        let (Some(local), Some(remote)) = (local, remote) else {
            return;
        };
        let ice = self.dtls.ice();
        let is_same = ice.GetSelectedCandidatePair().is_some_and(|known| {
            use crate::dom::bindings::codegen::Bindings::RTCIceTransportBinding::RTCIceCandidatePairMethods;
            known.Local().Candidate() == *local.candidate &&
                known.Remote().Candidate() == *remote.candidate
        });
        if is_same {
            return;
        }
        let global = self.global();
        let window = global.as_window();
        let local = RTCIceCandidate::new(cx, window, None, local);
        let remote = RTCIceCandidate::new(cx, window, None, remote);
        let pair = RTCIceCandidatePair::new(cx, window, &local, &remote);
        ice.set_pair(cx, &pair);
    }

    // Statistics.

    pub(crate) fn statistics(&self, cx: &mut CurrentRealm, selector: Selector) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let reply = StatisticsReply(Some((
            self.task_source(),
            Trusted::new(self),
            TrustedPromise::from(&promise),
            selector,
        )));
        let handle = self.peer().handle().clone();
        handle.stats(move |stats| reply.send(stats));
        promise
    }

    fn tell_statistics(
        &self,
        cx: &mut JSContext,
        promise: &RootedPromise,
        selector: Selector,
        stats: Stats,
    ) {
        let global = self.global();
        let facts = self.facts(selector, stats);
        let report = RTCStatsReport::new(cx, global.as_window(), statistics::report(&facts));
        promise.resolve_native(cx, &report);
    }

    fn facts(&self, selector: Selector, stats: Stats) -> Facts {
        let transceivers = self.all_transceivers();
        let peer = self.peer();
        let mid = |id| Some(peer.transceiver(id)?.mid.as_deref()?.to_owned());
        let senders = transceivers.iter().map(|transceiver| {
            let sender = transceiver.sender();
            let (source, sent) = sender.sender().stats();
            SenderFacts {
                id: transceiver.id().0,
                mid: mid(transceiver.id()),
                kind: sender.kind(),
                track: sender.track().map(|track| track.Id().to_string()),
                source,
                sent,
                codecs: peer.sending(transceiver.id()).map_or(Vec::new(), |sending| sending.codecs),
            }
        });
        let receivers = transceivers.iter().map(|transceiver| {
            let receiver = transceiver.receiver();
            ReceiverFacts {
                mid: mid(transceiver.id()),
                kind: kind_of(receiver.track().ty()),
                track: receiver.track().Id().to_string(),
                received: receiver.receiver().stats(),
                codecs: peer.receiving(transceiver.id()),
            }
        });
        let channels = self.channels.borrow();
        let channels = channels.iter().map(|channel| ChannelFacts {
            channel: channel.channel().0,
            label: channel.options().label.clone(),
            protocol: channel.options().protocol.clone(),
            state: channel.state().as_str(),
        });
        let ice = self.dtls.ice();
        let fragment = ice.GetLocalParameters().and_then(|known| known.usernameFragment);
        Facts {
            now: now(),
            wanted: match selector {
                Selector::All => Wanted::All,
                Selector::Sender(id) => Wanted::Sender(mid(id)),
                Selector::Receiver(id) => Wanted::Receiver(mid(id)),
            },
            stats,
            dtls_state: self.dtls.State().as_str(),
            ice_state: ice.State().as_str(),
            ice_role: ice.Role().as_str(),
            username_fragment: fragment.map(|fragment| fragment.to_string()),
            fingerprint: peer.certificate().fingerprint(),
            certificate: peer.certificate().der().to_vec(),
            senders: senders.collect(),
            receivers: receivers.collect(),
            channels: channels.collect(),
        }
    }

    // The end.

    /// Returns the channels that were open.
    fn end(&self) -> Vec<DomRoot<RTCDataChannel>> {
        if self.closed.replace(true) {
            return Vec::new();
        }
        self.peer().close();
        self.signaling_state.set(RTCSignalingState::Closed);
        self.ice_state.set(RTCIceConnectionState::Closed);
        self.connection_state.set(RTCPeerConnectionState::Closed);
        for transceiver in self.all_transceivers() {
            transceiver.sender().sender().set(None, &[]);
            transceiver.sender().sender().set_track(None);
            transceiver.receiver().receiver().end();
        }
        let channels = std::mem::take(&mut *self.channels.borrow_mut());
        let channels = channels.iter().filter(|channel| channel.cut());
        let channels = channels.map(|channel| DomRoot::from_ref(&**channel)).collect();
        if let Some(sctp) = self.sctp.get() {
            sctp.close();
        }
        self.dtls.close();
        self.global().as_window().calls().forget(self);
        channels
    }

    /// Of a page that has gone.
    pub(crate) fn shut(&self) {
        self.end();
    }
}

fn has(streams: &[DomRoot<MediaStream>], stream: &DomRoot<MediaStream>) -> bool {
    streams.iter().any(|other| other == stream)
}

type Asked = (SendableTaskSource, Trusted<RTCPeerConnection>, TrustedPromise, Selector);

/// Answers also if the connection closes before.
struct StatisticsReply(Option<Asked>);

impl StatisticsReply {
    fn send(mut self, stats: Stats) {
        self.answer(stats);
    }

    fn answer(&mut self, stats: Stats) {
        let Some((task_source, this, promise, selector)) = self.0.take() else {
            return;
        };
        task_source.queue(task!(call_statistics: move |cx| {
            let promise = promise.root(cx);
            this.root().tell_statistics(cx, &promise, selector, stats);
        }));
    }
}

impl Drop for StatisticsReply {
    fn drop(&mut self) {
        self.answer(Stats::default());
    }
}

fn offer_options(options: &RTCOfferOptions) -> OfferOptions {
    OfferOptions {
        ice_restart: options.iceRestart,
        receive_audio: options.offerToReceiveAudio,
        receive_video: options.offerToReceiveVideo,
    }
}

fn local_step(description: &RTCLocalSessionDescriptionInit) -> Step {
    Step::Local(description.type_.map(sdp_type), description.sdp.to_string())
}

fn remote_step(description: &RTCSessionDescriptionInit) -> Step {
    Step::Remote(sdp_type(description.type_), description.sdp.to_string())
}

fn candidate_step(candidate: &RTCIceCandidateInit) -> Fallible<Step> {
    let candidate = read_candidate(candidate);
    if !candidate.candidate.is_empty() && candidate.mid.is_none() && candidate.line.is_none() {
        return Err(Error::Type(c"one of sdpMid and sdpMLineIndex must be set".to_owned()));
    }
    Ok(Step::Candidate(candidate))
}

impl RTCPeerConnectionMethods<crate::DomTypeHolder> for RTCPeerConnection {
    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        configuration: &RTCConfiguration,
    ) -> Fallible<DomRoot<RTCPeerConnection>> {
        // Added for Sanderling: it would tell other machines of the page.
        if window.gives_up_prepared() {
            return Err(Error::NotSupported(None));
        }
        RTCPeerConnection::new(cx, window, proto, configuration)
    }

    event_handler!(negotiationneeded, GetOnnegotiationneeded, SetOnnegotiationneeded);
    event_handler!(icecandidate, GetOnicecandidate, SetOnicecandidate);
    event_handler!(icecandidateerror, GetOnicecandidateerror, SetOnicecandidateerror);
    event_handler!(signalingstatechange, GetOnsignalingstatechange, SetOnsignalingstatechange);
    event_handler!(
        iceconnectionstatechange,
        GetOniceconnectionstatechange,
        SetOniceconnectionstatechange
    );
    event_handler!(
        icegatheringstatechange,
        GetOnicegatheringstatechange,
        SetOnicegatheringstatechange
    );
    event_handler!(connectionstatechange, GetOnconnectionstatechange, SetOnconnectionstatechange);
    event_handler!(track, GetOntrack, SetOntrack);
    event_handler!(datachannel, GetOndatachannel, SetOndatachannel);
    event_handler!(addstream, GetOnaddstream, SetOnaddstream);
    event_handler!(removestream, GetOnremovestream, SetOnremovestream);

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-createoffer>
    fn CreateOffer(&self, cx: &mut CurrentRealm, options: &RTCOfferOptions) -> RootedPromise {
        self.chain(cx, Step::Offer(offer_options(options)), None)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-createoffer>
    fn CreateOffer_(
        &self,
        cx: &mut CurrentRealm,
        success: RootedCallback<RTCSessionDescriptionCallback>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
        options: &RTCOfferOptions,
    ) -> RootedPromise {
        let step = Step::Offer(offer_options(options));
        self.chain_with_callbacks(cx, step, Some(success), None, failure)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-createanswer>
    fn CreateAnswer(&self, cx: &mut CurrentRealm, _: &RTCAnswerOptions) -> RootedPromise {
        self.chain(cx, Step::Answer, None)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-createanswer>
    fn CreateAnswer_(
        &self,
        cx: &mut CurrentRealm,
        success: RootedCallback<RTCSessionDescriptionCallback>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    ) -> RootedPromise {
        self.chain_with_callbacks(cx, Step::Answer, Some(success), None, failure)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-setlocaldescription>
    fn SetLocalDescription(
        &self,
        cx: &mut CurrentRealm,
        description: &RTCLocalSessionDescriptionInit,
    ) -> RootedPromise {
        self.chain(cx, local_step(description), None)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-setlocaldescription>
    fn SetLocalDescription_(
        &self,
        cx: &mut CurrentRealm,
        description: &RTCLocalSessionDescriptionInit,
        success: RootedCallback<VoidFunction>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    ) -> RootedPromise {
        self.chain_with_callbacks(cx, local_step(description), None, Some(success), failure)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-setremotedescription>
    fn SetRemoteDescription(
        &self,
        cx: &mut CurrentRealm,
        description: &RTCSessionDescriptionInit,
    ) -> RootedPromise {
        self.chain(cx, remote_step(description), None)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-setremotedescription>
    fn SetRemoteDescription_(
        &self,
        cx: &mut CurrentRealm,
        description: &RTCSessionDescriptionInit,
        success: RootedCallback<VoidFunction>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    ) -> RootedPromise {
        self.chain_with_callbacks(cx, remote_step(description), None, Some(success), failure)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-addicecandidate>
    fn AddIceCandidate(
        &self,
        cx: &mut CurrentRealm,
        candidate: &RTCIceCandidateInit,
    ) -> RootedPromise {
        match candidate_step(candidate) {
            Ok(step) => self.chain(cx, step, None),
            Err(error) => {
                let promise = Promise::new_in_realm(cx);
                promise.reject_error(cx, error);
                promise
            },
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-addicecandidate>
    fn AddIceCandidate_(
        &self,
        cx: &mut CurrentRealm,
        candidate: &RTCIceCandidateInit,
        success: RootedCallback<VoidFunction>,
        failure: RootedCallback<RTCPeerConnectionErrorCallback>,
    ) -> RootedPromise {
        // Without a section it is the connection that refuses it.
        let step = Step::Candidate(read_candidate(candidate));
        self.chain_with_callbacks(cx, step, None, Some(success), failure)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-localdescription>
    fn GetLocalDescription(&self, cx: &mut JSContext) -> Option<DomRoot<RTCSessionDescription>> {
        self.GetPendingLocalDescription(cx).or_else(|| self.GetCurrentLocalDescription(cx))
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-currentlocaldesc>
    fn GetCurrentLocalDescription(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<RTCSessionDescription>> {
        let description = self.peer().local_description(false);
        self.description(cx, &self.current_local, description)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-pendinglocaldesc>
    fn GetPendingLocalDescription(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<RTCSessionDescription>> {
        let description = self.peer().local_description(true);
        self.description(cx, &self.pending_local, description)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-remotedescription>
    fn GetRemoteDescription(&self, cx: &mut JSContext) -> Option<DomRoot<RTCSessionDescription>> {
        self.GetPendingRemoteDescription(cx).or_else(|| self.GetCurrentRemoteDescription(cx))
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-currentremotedesc>
    fn GetCurrentRemoteDescription(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<RTCSessionDescription>> {
        let description = self.peer().remote_description(false);
        self.description(cx, &self.current_remote, description)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-pendingremotedesc>
    fn GetPendingRemoteDescription(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<RTCSessionDescription>> {
        let description = self.peer().remote_description(true);
        self.description(cx, &self.pending_remote, description)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-signaling-state>
    fn SignalingState(&self) -> RTCSignalingState {
        self.signaling_state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-ice-gathering-state>
    fn IceGatheringState(&self) -> RTCIceGatheringState {
        self.gathering_state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-ice-connection-state>
    fn IceConnectionState(&self) -> RTCIceConnectionState {
        self.ice_state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-connection-state>
    fn ConnectionState(&self) -> RTCPeerConnectionState {
        self.connection_state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-cantrickleicecandidates>
    fn GetCanTrickleIceCandidates(&self) -> Option<bool> {
        let peer = self.peer();
        let remote = peer.remote_description(true).or_else(|| peer.remote_description(false))?;
        let mut options = remote.sdp.lines().filter_map(|line| line.strip_prefix("a=ice-options:"));
        Some(options.any(|options| options.split(' ').any(|option| option.trim() == "trickle")))
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-restartice>
    fn RestartIce(&self) {
        self.peer().restart_ice();
        self.update_negotiation();
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-getconfiguration>
    fn GetConfiguration(&self) -> RootedTraceableBox<RTCConfiguration> {
        let settings = self.settings.borrow();
        let text = |text: &Option<String>| text.as_deref().map(DOMString::from);
        let servers = settings.servers.iter().map(|server| RTCIceServer {
            urls: StringOrStringSequence::StringSequence(
                server.urls.iter().map(|url| url.as_str().into()).collect(),
            ),
            username: text(&server.username),
            credential: text(&server.credential),
        });
        RootedTraceableBox::new(RTCConfiguration {
            iceServers: servers.collect(),
            iceTransportPolicy: settings.transport_policy,
            bundlePolicy: settings.bundle_policy,
            rtcpMuxPolicy: RTCRtcpMuxPolicy::Require,
            certificates: self.certificates.iter().map(|one| Dom::from_ref(&**one)).collect(),
            iceCandidatePoolSize: settings.pool_size,
        })
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-setconfiguration>
    fn SetConfiguration(&self, configuration: &RTCConfiguration) -> ErrorResult {
        if self.closed.get() {
            return Err(closed_error());
        }
        let refuse = |what: &str| Err(Error::InvalidModification(Some(format!("{what} is fixed"))));
        let certificates = &configuration.certificates;
        let same = certificates.len() == self.certificates.len() &&
            certificates.iter().zip(&self.certificates).all(|(new, old)| *old == &**new);
        if !certificates.is_empty() && !same {
            return refuse("certificates");
        }
        let settings = read_settings(configuration);
        if settings.bundle_policy != self.settings.borrow().bundle_policy {
            return refuse("bundlePolicy");
        }
        let has_begun = self.gathering_state.get() != RTCIceGatheringState::New;
        if has_begun && settings.pool_size != self.settings.borrow().pool_size {
            return refuse("iceCandidatePoolSize");
        }
        let only_relays = settings.transport_policy == RTCIceTransportPolicy::Relay;
        self.peer().configure(&settings.servers, only_relays).map_err(error_of)?;
        *self.settings.borrow_mut() = settings;
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-close>
    fn Close(&self) {
        for channel in self.end() {
            let channel = Trusted::new(&*channel);
            self.task_source().queue(task!(call_channel_closed: move |cx| {
                channel.root().tell_closed(cx);
            }));
        }
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-generatecertificate>
    fn GenerateCertificate(
        cx: &mut CurrentRealm,
        window: &Window,
        algorithm: RTCKeygenAlgorithmOrString,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        match RTCCertificate::generate(cx, window, &algorithm) {
            Ok(certificate) => promise.resolve_native(cx, &certificate),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-getsenders>
    fn GetSenders(&self) -> Vec<DomRoot<RTCRtpSender>> {
        self.open_transceivers().iter().map(|one| DomRoot::from_ref(one.sender())).collect()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-getreceivers>
    fn GetReceivers(&self) -> Vec<DomRoot<RTCRtpReceiver>> {
        self.open_transceivers().iter().map(|one| DomRoot::from_ref(one.receiver())).collect()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-gettransceivers>
    fn GetTransceivers(&self) -> Vec<DomRoot<RTCRtpTransceiver>> {
        self.all_transceivers()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-addtrack>
    fn AddTrack(
        &self,
        cx: &mut JSContext,
        track: &MediaStreamTrack,
        streams: &[&MediaStream],
    ) -> Fallible<DomRoot<RTCRtpSender>> {
        self.add_track(cx, track, streams.iter().map(|stream| stream.id().to_owned()).collect())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-removetrack>
    fn RemoveTrack(&self, sender: &RTCRtpSender) -> ErrorResult {
        if self.closed.get() {
            return Err(closed_error());
        }
        if sender.connection().number() != self.number {
            let message = "The sender belongs to another connection";
            return Err(Error::InvalidAccess(Some(message.to_owned())));
        }
        if sender.track().is_none() {
            return Ok(());
        }
        self.peer().remove_track(sender.id()).map_err(error_of)?;
        sender.set_track(None);
        self.update_negotiation();
        Ok(())
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-addtransceiver>
    fn AddTransceiver(
        &self,
        cx: &mut JSContext,
        track_or_kind: MediaStreamTrackOrString,
        init: &RTCRtpTransceiverInit,
    ) -> Fallible<DomRoot<RTCRtpTransceiver>> {
        let (kind, track) = match &track_or_kind {
            MediaStreamTrackOrString::MediaStreamTrack(track) => (kind_of(track.ty()), Some(track)),
            MediaStreamTrackOrString::String(kind) => match &*kind.to_string() {
                "audio" => (Kind::Audio, None),
                "video" => (Kind::Video, None),
                _ => return Err(Error::Type(c"The kind is neither audio nor video".to_owned())),
            },
        };
        let Some(direction) = direction_of(init.direction) else {
            return Err(Error::Type(c"A new transceiver cannot be stopped".to_owned()));
        };
        let is_wrong = |rate: f64| rate < 0.0;
        if kind == Kind::Video &&
            init.sendEncodings.iter().any(|one| one.maxFramerate.is_some_and(|rate| is_wrong(*rate)))
        {
            return Err(Error::Range(c"maxFramerate is less than 0".to_owned()));
        }
        let encodings = encodings_of(&init.sendEncodings, kind);
        let streams: Vec<_> = init.streams.iter().map(|stream| stream.id().to_owned()).collect();
        let name = track.map(|track| track.Id().to_string());
        let id = self
            .peer()
            .add_transceiver(kind, direction, name.as_deref(), &streams, &encodings)
            .map_err(error_of)?;
        self.add(cx, id, track.map(|track| &**track))
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-sctp>
    fn GetSctp(&self) -> Option<DomRoot<RTCSctpTransport>> {
        self.sctp.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-peerconnection-createdatachannel>
    fn CreateDataChannel(
        &self,
        cx: &mut JSContext,
        label: USVString,
        init: &RTCDataChannelInit,
    ) -> Fallible<DomRoot<RTCDataChannel>> {
        if self.closed.get() {
            return Err(closed_error());
        }
        let negotiated = match (init.negotiated, init.id) {
            (true, None) => {
                return Err(Error::Type(c"A negotiated channel needs an id".to_owned()));
            },
            (true, id) => id,
            // The id is ignored otherwise.
            (false, _) => None,
        };
        let options = ChannelOptions {
            label: label.0,
            protocol: init.protocol.0.clone(),
            ordered: init.ordered,
            reliability: match (init.maxPacketLifeTime, init.maxRetransmits) {
                (Some(_), Some(_)) => {
                    return Err(Error::Type(
                        c"maxPacketLifeTime and maxRetransmits exclude each other".to_owned(),
                    ));
                },
                (Some(time), None) => Reliability::MaxPacketLifeTime(time),
                (None, Some(count)) => Reliability::MaxRetransmits(count),
                (None, None) => Reliability::Reliable,
            },
            negotiated,
        };
        let id = self.peer().create_channel(options.clone()).map_err(error_of)?;
        let global = self.global();
        let channel = RTCDataChannel::new(cx, global.as_window(), self, id, options);
        self.channels.borrow_mut().push(Dom::from_ref(&*channel));
        self.update_negotiation();
        Ok(channel)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcpeerconnection-getstats>
    fn GetStats(
        &self,
        cx: &mut CurrentRealm,
        selector: Option<&MediaStreamTrack>,
    ) -> RootedPromise {
        let Some(track) = selector else {
            return self.statistics(cx, Selector::All);
        };
        let mut found = Vec::new();
        for transceiver in self.all_transceivers() {
            let is_sent = transceiver.sender().track().is_some_and(|sent| &*sent == track);
            if is_sent {
                found.push(Selector::Sender(transceiver.id()));
            }
            if transceiver.receiver().track() == track {
                found.push(Selector::Receiver(transceiver.id()));
            }
        }
        if let [selector] = found[..] {
            return self.statistics(cx, selector);
        }
        let promise = Promise::new_in_realm(cx);
        let message = "There is not exactly one sender or receiver for the track";
        promise.reject_error(cx, Error::InvalidAccess(Some(message.to_owned())));
        promise
    }

    fn AddStream(&self, cx: &mut JSContext, stream: &MediaStream) -> ErrorResult {
        if self.closed.get() {
            return Err(closed_error());
        }
        if self.local_streams.borrow().iter().any(|known| *known == stream) {
            return Ok(());
        }
        self.local_streams.borrow_mut().push(Dom::from_ref(stream));
        let tracks: Vec<_> =
            stream.get_tracks().iter().map(|track| DomRoot::from_ref(&**track)).collect();
        let sent: Vec<_> =
            self.all_transceivers().iter().filter_map(|one| one.sender().track()).collect();
        for track in tracks.iter().filter(|track| !sent.contains(track)) {
            self.add_track(cx, track, vec![stream.id().to_owned()])?;
        }
        Ok(())
    }

    fn RemoveStream(&self, stream: &MediaStream) -> ErrorResult {
        if self.closed.get() {
            return Err(closed_error());
        }
        self.local_streams.borrow_mut().retain(|known| *known != stream);
        for transceiver in self.all_transceivers() {
            let sender = transceiver.sender();
            let is_of_stream = sender.track().is_some_and(|track| {
                stream.get_tracks().iter().any(|known| **known == *track)
            });
            if is_of_stream {
                self.RemoveTrack(sender)?;
            }
        }
        Ok(())
    }

    fn GetLocalStreams(&self) -> Vec<DomRoot<MediaStream>> {
        self.local_streams.borrow().iter().map(|stream| DomRoot::from_ref(&**stream)).collect()
    }

    fn GetRemoteStreams(&self) -> Vec<DomRoot<MediaStream>> {
        self.remote_streams.borrow().iter().map(|stream| DomRoot::from_ref(&**stream)).collect()
    }
}
