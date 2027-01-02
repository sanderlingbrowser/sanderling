/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling.
// https://w3c.github.io/picture-in-picture/#event-types
[Exposed=Window]
interface PictureInPictureEvent : Event {
  constructor(DOMString type, PictureInPictureEventInit eventInitDict);
  [SameObject] readonly attribute PictureInPictureWindow pictureInPictureWindow;
};

dictionary PictureInPictureEventInit : EventInit {
  required PictureInPictureWindow pictureInPictureWindow;
};
