/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#rtccertificate-interface

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface RTCCertificate {
    readonly attribute DOMHighResTimeStamp expires;
    sequence<RTCDtlsFingerprint> getFingerprints();
};

dictionary RTCDtlsFingerprint {
    DOMString algorithm;
    DOMString value;
};
