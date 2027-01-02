/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#rtcdtmfsender

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface RTCDTMFSender : EventTarget {
    [Throws] undefined insertDTMF(DOMString tones,
                                  optional unsigned long duration = 100,
                                  optional unsigned long interToneGap = 70);
    attribute EventHandler ontonechange;
    readonly attribute boolean canInsertDTMF;
    readonly attribute DOMString toneBuffer;
};
