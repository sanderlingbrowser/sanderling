/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling.
// https://drafts.csswg.org/css-contain-2/#content-visibility-auto-state-change
[Exposed=Window]
interface ContentVisibilityAutoStateChangeEvent : Event {
  constructor(DOMString type, optional ContentVisibilityAutoStateChangeEventInit eventInitDict = {});
  readonly attribute boolean skipped;
};

dictionary ContentVisibilityAutoStateChangeEventInit : EventInit {
  boolean skipped = false;
};
