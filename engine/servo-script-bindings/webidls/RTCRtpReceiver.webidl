/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#rtcrtpreceiver-interface

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface RTCRtpReceiver {
    readonly attribute MediaStreamTrack track;
    readonly attribute RTCDtlsTransport? transport;
    static RTCRtpCapabilities? getCapabilities(DOMString kind);
    RTCRtpReceiveParameters getParameters();
    sequence<RTCRtpContributingSource> getContributingSources();
    sequence<RTCRtpSynchronizationSource> getSynchronizationSources();
    [NewObject] Promise<RTCStatsReport> getStats();
};

dictionary RTCRtpReceiveParameters : RTCRtpParameters {
};

dictionary RTCRtpContributingSource {
    required DOMHighResTimeStamp timestamp;
    required unsigned long source;
    double audioLevel;
    required unsigned long rtpTimestamp;
};

dictionary RTCRtpSynchronizationSource : RTCRtpContributingSource {
};
