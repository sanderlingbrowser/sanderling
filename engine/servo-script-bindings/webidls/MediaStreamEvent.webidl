/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Removed from the specification, but still in Chrome and Safari: the event of onaddstream.

[Exposed=Window, Pref="dom_webrtc_enabled"]
interface MediaStreamEvent : Event {
    constructor(DOMString type, optional MediaStreamEventInit eventInitDict = {});
    readonly attribute MediaStream? stream;
};

dictionary MediaStreamEventInit : EventInit {
    MediaStream? stream = null;
};
