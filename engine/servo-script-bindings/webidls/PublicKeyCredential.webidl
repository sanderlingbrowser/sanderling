/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
/*
 * Added for Sanderling. The origin of this IDL file is
 * https://www.w3.org/TR/webauthn-3/
 */

// https://www.w3.org/TR/webauthn-3/#iface-pkcredential
[Pref="dom_credential_management_enabled", Exposed=Window, SecureContext]
interface PublicKeyCredential : Credential {
  readonly attribute ArrayBuffer rawId;
  [SameObject] readonly attribute AuthenticatorResponse response;
  readonly attribute DOMString? authenticatorAttachment;
  AuthenticationExtensionsClientOutputs getClientExtensionResults();
  static Promise<boolean> isConditionalMediationAvailable();
  static Promise<boolean> isUserVerifyingPlatformAuthenticatorAvailable();
  static Promise<record<DOMString, boolean>> getClientCapabilities();
  object toJSON();
  [Throws] static PublicKeyCredentialCreationOptions parseCreationOptionsFromJSON(
      PublicKeyCredentialCreationOptionsJSON options);
  [Throws] static PublicKeyCredentialRequestOptions parseRequestOptionsFromJSON(
      PublicKeyCredentialRequestOptionsJSON options);
};

// https://www.w3.org/TR/webauthn-3/#iface-authenticatorresponse
[Pref="dom_credential_management_enabled", Exposed=Window, SecureContext]
interface AuthenticatorResponse {
  readonly attribute ArrayBuffer clientDataJSON;
};

// https://www.w3.org/TR/webauthn-3/#iface-authenticatorattestationresponse
[Pref="dom_credential_management_enabled", Exposed=Window, SecureContext]
interface AuthenticatorAttestationResponse : AuthenticatorResponse {
  readonly attribute ArrayBuffer attestationObject;
  sequence<DOMString> getTransports();
  ArrayBuffer getAuthenticatorData();
  ArrayBuffer? getPublicKey();
  COSEAlgorithmIdentifier getPublicKeyAlgorithm();
};

// https://www.w3.org/TR/webauthn-3/#iface-authenticatorassertionresponse
[Pref="dom_credential_management_enabled", Exposed=Window, SecureContext]
interface AuthenticatorAssertionResponse : AuthenticatorResponse {
  readonly attribute ArrayBuffer authenticatorData;
  readonly attribute ArrayBuffer signature;
  readonly attribute ArrayBuffer? userHandle;
};

typedef long COSEAlgorithmIdentifier;

// https://www.w3.org/TR/webauthn-3/#dictdef-publickeycredentialcreationoptions
dictionary PublicKeyCredentialCreationOptions {
  required PublicKeyCredentialRpEntity rp;
  required PublicKeyCredentialUserEntity user;
  required BufferSource challenge;
  required sequence<PublicKeyCredentialParameters> pubKeyCredParams;
  unsigned long timeout;
  sequence<PublicKeyCredentialDescriptor> excludeCredentials;
  AuthenticatorSelectionCriteria authenticatorSelection;
  DOMString attestation = "none";
  AuthenticationExtensionsClientInputs extensions;
};

dictionary PublicKeyCredentialRequestOptions {
  required BufferSource challenge;
  unsigned long timeout;
  USVString rpId;
  sequence<PublicKeyCredentialDescriptor> allowCredentials;
  DOMString userVerification = "preferred";
  AuthenticationExtensionsClientInputs extensions;
};

dictionary PublicKeyCredentialRpEntity {
  required DOMString name;
  DOMString id;
};

dictionary PublicKeyCredentialUserEntity {
  required DOMString name;
  required BufferSource id;
  required DOMString displayName;
};

dictionary PublicKeyCredentialParameters {
  required DOMString type;
  required COSEAlgorithmIdentifier alg;
};

dictionary PublicKeyCredentialDescriptor {
  required DOMString type;
  required BufferSource id;
  sequence<DOMString> transports;
};

dictionary AuthenticatorSelectionCriteria {
  DOMString authenticatorAttachment;
  DOMString residentKey;
  boolean requireResidentKey = false;
  DOMString userVerification = "preferred";
};

dictionary AuthenticationExtensionsClientInputs {
  USVString appid;
  boolean credProps;
};

dictionary AuthenticationExtensionsClientOutputs {
  boolean appid;
  CredentialPropertiesOutput credProps;
};

dictionary CredentialPropertiesOutput {
  boolean rk;
};

// The same as JSON, with bytes as text.
dictionary PublicKeyCredentialCreationOptionsJSON {
  required PublicKeyCredentialRpEntity rp;
  required PublicKeyCredentialUserEntityJSON user;
  required DOMString challenge;
  required sequence<PublicKeyCredentialParameters> pubKeyCredParams;
  unsigned long timeout;
  sequence<PublicKeyCredentialDescriptorJSON> excludeCredentials;
  AuthenticatorSelectionCriteria authenticatorSelection;
  DOMString attestation = "none";
  AuthenticationExtensionsClientInputs extensions;
};

dictionary PublicKeyCredentialRequestOptionsJSON {
  required DOMString challenge;
  unsigned long timeout;
  DOMString rpId;
  sequence<PublicKeyCredentialDescriptorJSON> allowCredentials;
  DOMString userVerification = "preferred";
  AuthenticationExtensionsClientInputs extensions;
};

dictionary PublicKeyCredentialUserEntityJSON {
  required DOMString id;
  required DOMString name;
  required DOMString displayName;
};

dictionary PublicKeyCredentialDescriptorJSON {
  required DOMString type;
  required DOMString id;
  sequence<DOMString> transports;
};

dictionary RegistrationResponseJSON {
  required DOMString id;
  required DOMString rawId;
  required AuthenticatorAttestationResponseJSON response;
  DOMString authenticatorAttachment;
  required AuthenticationExtensionsClientOutputs clientExtensionResults;
  required DOMString type;
};

dictionary AuthenticatorAttestationResponseJSON {
  required DOMString clientDataJSON;
  required DOMString authenticatorData;
  required sequence<DOMString> transports;
  DOMString publicKey;
  required long long publicKeyAlgorithm;
  required DOMString attestationObject;
};

dictionary AuthenticationResponseJSON {
  required DOMString id;
  required DOMString rawId;
  required AuthenticatorAssertionResponseJSON response;
  DOMString authenticatorAttachment;
  required AuthenticationExtensionsClientOutputs clientExtensionResults;
  required DOMString type;
};

dictionary AuthenticatorAssertionResponseJSON {
  required DOMString clientDataJSON;
  required DOMString authenticatorData;
  required DOMString signature;
  DOMString userHandle;
};
