/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling.
// https://w3c.github.io/encrypted-media/
//
// There are no key systems, so nobody ever gets a MediaKeySystemAccess or MediaKeys. Pages look
// whether these are there before they ask, and only tell the user what is wrong after they have.

enum MediaKeysRequirement {
  "required",
  "optional",
  "not-allowed",
};

dictionary MediaKeySystemMediaCapability {
  DOMString contentType = "";
  DOMString? encryptionScheme = null;
  DOMString robustness = "";
};

dictionary MediaKeySystemConfiguration {
  DOMString label = "";
  sequence<DOMString> initDataTypes = [];
  sequence<MediaKeySystemMediaCapability> audioCapabilities = [];
  sequence<MediaKeySystemMediaCapability> videoCapabilities = [];
  MediaKeysRequirement distinctiveIdentifier = "optional";
  MediaKeysRequirement persistentState = "optional";
  sequence<DOMString> sessionTypes;
};

partial interface Navigator {
  [SecureContext] Promise<MediaKeySystemAccess> requestMediaKeySystemAccess(
      DOMString keySystem, sequence<MediaKeySystemConfiguration> supportedConfigurations);
};

[SecureContext, Exposed=Window]
interface MediaKeySystemAccess {
  readonly attribute DOMString keySystem;
  MediaKeySystemConfiguration getConfiguration();
  Promise<MediaKeys> createMediaKeys();
};

[SecureContext, Exposed=Window]
interface MediaKeys {
  Promise<boolean> setServerCertificate(BufferSource serverCertificate);
};

partial interface HTMLMediaElement {
  [SecureContext] readonly attribute MediaKeys? mediaKeys;
  attribute EventHandler onencrypted;
  attribute EventHandler onwaitingforkey;
  [SecureContext] Promise<undefined> setMediaKeys(MediaKeys? mediaKeys);
};

[SecureContext, Exposed=Window]
interface MediaEncryptedEvent : Event {
  constructor(DOMString type, optional MediaEncryptedEventInit eventInitDict = {});
  readonly attribute DOMString initDataType;
  readonly attribute ArrayBuffer? initData;
};

dictionary MediaEncryptedEventInit : EventInit {
  DOMString initDataType = "";
  ArrayBuffer? initData = null;
};
