/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/push-api/#pushmanager-interface
[Func="PushManager::is_enabled", SecureContext, Exposed=(Window,Worker)]
interface PushManager {
  static readonly attribute any supportedContentEncodings;

  [NewObject] Promise<PushSubscription> subscribe(optional PushSubscriptionOptionsInit options = {});
  [NewObject] Promise<PushSubscription?> getSubscription();
  [NewObject] Promise<PermissionState> permissionState(optional PushSubscriptionOptionsInit options = {});
};

dictionary PushSubscriptionOptionsInit {
  boolean userVisibleOnly = false;
  (BufferSource or DOMString)? applicationServerKey = null;
};

// https://w3c.github.io/push-api/#extensions-to-the-serviceworkerregistration-interface
partial interface ServiceWorkerRegistration {
  [SameObject, Func="PushManager::is_enabled"] readonly attribute PushManager pushManager;
};

// https://w3c.github.io/push-api/#extensions-to-the-serviceworkerglobalscope-interface
partial interface ServiceWorkerGlobalScope {
  [Func="PushManager::is_enabled"] attribute EventHandler onpush;
  [Func="PushManager::is_enabled"] attribute EventHandler onpushsubscriptionchange;
};
