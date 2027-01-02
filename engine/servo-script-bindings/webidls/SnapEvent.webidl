/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling.
// https://drafts.csswg.org/css-scroll-snap-2/#snapevent-interface
[Exposed=Window]
interface SnapEvent : Event {
  constructor(DOMString type, optional SnapEventInit eventInitDict = {});
  readonly attribute Node? snapTargetBlock;
  readonly attribute Node? snapTargetInline;
};

dictionary SnapEventInit : EventInit {
  Node? snapTargetBlock = null;
  Node? snapTargetInline = null;
};
