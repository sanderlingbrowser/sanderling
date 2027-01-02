/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/web-animations-1/#animation

[Exposed=Window, Pref="dom_web_animations_enabled"]
interface Animation : EventTarget {
  constructor(optional AnimationEffect? effect = null,
              optional AnimationTimeline? timeline);
              attribute DOMString                id;
              attribute AnimationEffect?         effect;
              attribute AnimationTimeline?       timeline;
  [SetterThrows] attribute CSSNumberish?         startTime;
  [SetterThrows] attribute CSSNumberish?         currentTime;
              attribute double                   playbackRate;
  // https://drafts.csswg.org/web-animations-2/#the-animation-interface
  readonly attribute double?                  overallProgress;
  // https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangestart
  // (TimelineRangeOffset or CSSNumericValue or CSSKeywordValue or DOMString)
  [SetterThrows] attribute any                rangeStart;
  [SetterThrows] attribute any                rangeEnd;
  readonly attribute AnimationPlayState       playState;
  readonly attribute AnimationReplaceState    replaceState;
  readonly attribute boolean                  pending;
  readonly attribute Promise<Animation>       ready;
  readonly attribute Promise<Animation>       finished;
              attribute EventHandler             onfinish;
              attribute EventHandler             oncancel;
              attribute EventHandler             onremove;
  undefined cancel();
  [Throws] undefined finish();
  [Throws] undefined play();
  undefined pause();
  [Throws] undefined updatePlaybackRate(double playbackRate);
  [Throws] undefined reverse();
  undefined persist();
  [CEReactions, Throws]
  undefined commitStyles();
};

// https://drafts.csswg.org/web-animations-2/#dictdef-timelinerangeoffset
dictionary TimelineRangeOffset {
  CSSOMString? rangeName;
  CSSNumericValue offset;
};

enum AnimationPlayState { "idle", "running", "paused", "finished" };

enum AnimationReplaceState { "active", "removed", "persisted" };
