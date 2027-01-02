/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://w3c.github.io/push-api/#pushsubscriptionoptions-interface
[Func="PushManager::is_enabled", SecureContext, Exposed=(Window,Worker)]
interface PushSubscriptionOptions {
  readonly attribute boolean userVisibleOnly;
  // Always the same buffer.
  readonly attribute ArrayBuffer? applicationServerKey;
};
