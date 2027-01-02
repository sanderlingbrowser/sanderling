/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#rtcrtpsender-interface

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface RTCRtpSender {
    readonly attribute MediaStreamTrack? track;
    readonly attribute RTCDtlsTransport? transport;
    static RTCRtpCapabilities? getCapabilities(DOMString kind);
    Promise<undefined> setParameters(RTCRtpSendParameters parameters);
    RTCRtpSendParameters getParameters();
    Promise<undefined> replaceTrack(MediaStreamTrack? withTrack);
    [Throws] undefined setStreams(MediaStream... streams);
    [NewObject] Promise<RTCStatsReport> getStats();
};

partial interface RTCRtpSender {
    readonly attribute RTCDTMFSender? dtmf;
};

dictionary RTCRtpParameters {
    required sequence<RTCRtpHeaderExtensionParameters> headerExtensions;
    required RTCRtcpParameters rtcp;
    required sequence<RTCRtpCodecParameters> codecs;
};

dictionary RTCRtpSendParameters : RTCRtpParameters {
    // Required in the specification, which gives another error if it is missing.
    DOMString transactionId;
    required sequence<RTCRtpEncodingParameters> encodings;
    RTCDegradationPreference degradationPreference;
};

enum RTCDegradationPreference {
    "maintain-framerate",
    "maintain-resolution",
    "balanced",
    "maintain-framerate-and-resolution"
};

dictionary RTCRtpCodingParameters {
    DOMString rid;
};

dictionary RTCRtpEncodingParameters : RTCRtpCodingParameters {
    boolean active = true;
    unsigned long maxBitrate;
    double maxFramerate;
    double scaleResolutionDownBy;
};

dictionary RTCRtpHeaderExtensionParameters {
    required DOMString uri;
    required unsigned short id;
    boolean encrypted = false;
};

dictionary RTCRtcpParameters {
    DOMString cname;
    boolean reducedSize;
};

dictionary RTCRtpCodec {
    required DOMString mimeType;
    required unsigned long clockRate;
    unsigned short channels;
    DOMString sdpFmtpLine;
};

dictionary RTCRtpCodecParameters : RTCRtpCodec {
    required octet payloadType;
};

dictionary RTCRtpCapabilities {
    required sequence<RTCRtpCodec> codecs;
    required sequence<RTCRtpHeaderExtensionCapability> headerExtensions;
};

dictionary RTCRtpHeaderExtensionCapability {
    required DOMString uri;
};
