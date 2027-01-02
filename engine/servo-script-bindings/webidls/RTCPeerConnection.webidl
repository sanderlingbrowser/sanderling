/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#interface-definition

[Exposed=Window, Pref="dom_webrtc_enabled", LegacyWindowAlias=webkitRTCPeerConnection]
interface RTCPeerConnection : EventTarget {
    [Throws] constructor(optional RTCConfiguration configuration = {});
    Promise<RTCSessionDescriptionInit> createOffer(optional RTCOfferOptions options = {});
    Promise<RTCSessionDescriptionInit> createAnswer(optional RTCAnswerOptions options = {});
    Promise<undefined> setLocalDescription(optional RTCLocalSessionDescriptionInit description = {});
    readonly attribute RTCSessionDescription? localDescription;
    readonly attribute RTCSessionDescription? currentLocalDescription;
    readonly attribute RTCSessionDescription? pendingLocalDescription;
    Promise<undefined> setRemoteDescription(RTCSessionDescriptionInit description);
    readonly attribute RTCSessionDescription? remoteDescription;
    readonly attribute RTCSessionDescription? currentRemoteDescription;
    readonly attribute RTCSessionDescription? pendingRemoteDescription;
    Promise<undefined> addIceCandidate(optional RTCIceCandidateInit candidate = {});
    readonly attribute RTCSignalingState signalingState;
    readonly attribute RTCIceGatheringState iceGatheringState;
    readonly attribute RTCIceConnectionState iceConnectionState;
    readonly attribute RTCPeerConnectionState connectionState;
    readonly attribute boolean? canTrickleIceCandidates;
    undefined restartIce();
    RTCConfiguration getConfiguration();
    [Throws] undefined setConfiguration(optional RTCConfiguration configuration = {});
    undefined close();
    attribute EventHandler onnegotiationneeded;
    attribute EventHandler onicecandidate;
    attribute EventHandler onicecandidateerror;
    attribute EventHandler onsignalingstatechange;
    attribute EventHandler oniceconnectionstatechange;
    attribute EventHandler onicegatheringstatechange;
    attribute EventHandler onconnectionstatechange;

    // Legacy Interface Extensions
    Promise<undefined> createOffer(RTCSessionDescriptionCallback successCallback,
                                   RTCPeerConnectionErrorCallback failureCallback,
                                   optional RTCOfferOptions options = {});
    Promise<undefined> setLocalDescription(RTCLocalSessionDescriptionInit description,
                                           VoidFunction successCallback,
                                           RTCPeerConnectionErrorCallback failureCallback);
    Promise<undefined> createAnswer(RTCSessionDescriptionCallback successCallback,
                                    RTCPeerConnectionErrorCallback failureCallback);
    Promise<undefined> setRemoteDescription(RTCSessionDescriptionInit description,
                                            VoidFunction successCallback,
                                            RTCPeerConnectionErrorCallback failureCallback);
    Promise<undefined> addIceCandidate(RTCIceCandidateInit candidate,
                                       VoidFunction successCallback,
                                       RTCPeerConnectionErrorCallback failureCallback);

    // Removed from the specification, but still in Chrome and Safari, and used by old sites.
    [Throws] undefined addStream(MediaStream stream);
    [Throws] undefined removeStream(MediaStream stream);
    sequence<MediaStream> getLocalStreams();
    sequence<MediaStream> getRemoteStreams();
    attribute EventHandler onaddstream;
    attribute EventHandler onremovestream;
};

callback RTCSessionDescriptionCallback = undefined (RTCSessionDescriptionInit description);
callback RTCPeerConnectionErrorCallback = undefined (DOMException error);

partial interface RTCPeerConnection {
    [NewObject] static Promise<RTCCertificate> generateCertificate((RTCKeygenAlgorithm or DOMString) keygenAlgorithm);
};

partial interface RTCPeerConnection {
    sequence<RTCRtpSender> getSenders();
    sequence<RTCRtpReceiver> getReceivers();
    sequence<RTCRtpTransceiver> getTransceivers();
    [Throws] RTCRtpSender addTrack(MediaStreamTrack track, MediaStream... streams);
    [Throws] undefined removeTrack(RTCRtpSender sender);
    [Throws] RTCRtpTransceiver addTransceiver((MediaStreamTrack or DOMString) trackOrKind,
                                              optional RTCRtpTransceiverInit init = {});
    attribute EventHandler ontrack;
};

partial interface RTCPeerConnection {
    readonly attribute RTCSctpTransport? sctp;
    [Throws] RTCDataChannel createDataChannel(USVString label,
                                              optional RTCDataChannelInit dataChannelDict = {});
    attribute EventHandler ondatachannel;
};

partial interface RTCPeerConnection {
    [NewObject] Promise<RTCStatsReport> getStats(optional MediaStreamTrack? selector = null);
};

// What generateCertificate() reads of the algorithms of the Web Cryptography API.
dictionary RTCKeygenAlgorithm {
    required DOMString name;
    DOMString namedCurve;
    [EnforceRange] unsigned long long expires;
};

dictionary RTCConfiguration {
    sequence<RTCIceServer> iceServers = [];
    RTCIceTransportPolicy iceTransportPolicy = "all";
    RTCBundlePolicy bundlePolicy = "balanced";
    RTCRtcpMuxPolicy rtcpMuxPolicy = "require";
    sequence<RTCCertificate> certificates = [];
    [EnforceRange] octet iceCandidatePoolSize = 0;
};

enum RTCIceTransportPolicy {
    "relay",
    "all"
};

enum RTCBundlePolicy {
    "balanced",
    "max-compat",
    "max-bundle"
};

enum RTCRtcpMuxPolicy {
    "require"
};

dictionary RTCIceServer {
    required (DOMString or sequence<DOMString>) urls;
    DOMString username;
    DOMString credential;
};

dictionary RTCOfferAnswerOptions {
};

dictionary RTCOfferOptions : RTCOfferAnswerOptions {
    boolean iceRestart = false;
    boolean offerToReceiveAudio;
    boolean offerToReceiveVideo;
};

dictionary RTCAnswerOptions : RTCOfferAnswerOptions {
};

enum RTCIceGatheringState {
    "new",
    "gathering",
    "complete"
};

enum RTCPeerConnectionState {
    "closed",
    "failed",
    "disconnected",
    "new",
    "connecting",
    "connected"
};

enum RTCIceConnectionState {
    "closed",
    "failed",
    "disconnected",
    "new",
    "checking",
    "completed",
    "connected"
};

enum RTCSignalingState {
    "stable",
    "have-local-offer",
    "have-remote-offer",
    "have-local-pranswer",
    "have-remote-pranswer",
    "closed"
};

dictionary RTCRtpTransceiverInit {
    RTCRtpTransceiverDirection direction = "sendrecv";
    sequence<MediaStream> streams = [];
    sequence<RTCRtpEncodingParameters> sendEncodings = [];
};
