/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/web-animations-1/#animationtimeline
[Exposed=Window]
interface AnimationTimeline {
  // https://drafts.csswg.org/web-animations-2/#the-animationtimeline-interface
  readonly attribute CSSNumberish? currentTime;
  readonly attribute CSSNumberish? duration;
};
