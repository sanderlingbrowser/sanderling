/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/webrtc-pc/#rtcdtmftonechangeevent

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface RTCDTMFToneChangeEvent : Event {
    constructor(DOMString type, optional RTCDTMFToneChangeEventInit eventInitDict = {});
    readonly attribute DOMString tone;
};

dictionary RTCDTMFToneChangeEventInit : EventInit {
    DOMString tone = "";
};
