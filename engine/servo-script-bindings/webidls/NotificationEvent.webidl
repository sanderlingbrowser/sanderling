/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://notifications.spec.whatwg.org/#notificationevent
[Exposed=ServiceWorker, Pref="dom_notification_enabled"]
interface NotificationEvent : ExtendableEvent {
  [Throws] constructor(DOMString type, NotificationEventInit eventInitDict);
  readonly attribute Notification notification;
  readonly attribute DOMString action;
};

dictionary NotificationEventInit : ExtendableEventInit {
  required Notification notification;
  DOMString action = "";
};
