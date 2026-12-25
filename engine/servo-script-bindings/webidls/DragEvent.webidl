/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Sanderling: Editors ask whether a paste is a `DragEvent` and stop if there is no such thing.
// https://html.spec.whatwg.org/multipage/#dragevent
[Exposed=Window]
interface DragEvent : MouseEvent {
    [Throws] constructor(DOMString type, optional DragEventInit eventInitDict = {});
    readonly attribute DataTransfer? dataTransfer;
};

dictionary DragEventInit : MouseEventInit {
    DataTransfer? dataTransfer = null;
};
