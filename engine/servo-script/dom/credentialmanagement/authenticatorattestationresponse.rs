/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://www.w3.org/TR/webauthn-3/#iface-authenticatorattestationresponse>

use dom_struct::dom_struct;
use js::context::JSContext;
use js::typedarray::HeapArrayBuffer;
use sanderling_passkeys::public_key;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::trace::RootedTraceableBox;

use crate::dom::authenticatorresponse::{AuthenticatorResponse, Bytes};
use crate::dom::bindings::codegen::Bindings::PublicKeyCredentialBinding::{
    AuthenticatorAttestationResponseJSON, AuthenticatorAttestationResponseMethods,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct AuthenticatorAttestationResponse {
    response: AuthenticatorResponse,
    attestation: Bytes,
    authenticator_data: Bytes,
    transports: Vec<String>,
    algorithm: i32,
    public_key: Option<Bytes>,
}

impl AuthenticatorAttestationResponse {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        client_data: Vec<u8>,
        attestation: Vec<u8>,
        authenticator_data: Vec<u8>,
        transports: Vec<String>,
    ) -> DomRoot<Self> {
        let (algorithm, public_key) = public_key(&authenticator_data).unwrap_or_default();
        let response = Self {
            response: AuthenticatorResponse::new_inherited(client_data),
            attestation: Bytes::new(attestation),
            authenticator_data: Bytes::new(authenticator_data),
            transports,
            algorithm,
            public_key: public_key.map(Bytes::new),
        };
        reflect_dom_object(cx, Box::new(response), global)
    }

    pub(crate) fn to_json(&self) -> AuthenticatorAttestationResponseJSON {
        let client_data = self.upcast::<AuthenticatorResponse>().client_data();
        AuthenticatorAttestationResponseJSON {
            clientDataJSON: client_data.as_text().into(),
            authenticatorData: self.authenticator_data.as_text().into(),
            transports: self.GetTransports(),
            publicKey: self.public_key.as_ref().map(|key| key.as_text().into()),
            publicKeyAlgorithm: self.algorithm.into(),
            attestationObject: self.attestation.as_text().into(),
        }
    }
}

impl AuthenticatorAttestationResponseMethods<crate::DomTypeHolder>
    for AuthenticatorAttestationResponse
{
    fn AttestationObject(&self, cx: &mut JSContext) -> RootedTraceableBox<HeapArrayBuffer> {
        self.attestation.buffer(cx)
    }

    fn GetTransports(&self) -> Vec<DOMString> {
        let transports = self.transports.iter().cloned();
        transports.map(DOMString::from).collect()
    }

    fn GetAuthenticatorData(&self, cx: &mut JSContext) -> RootedTraceableBox<HeapArrayBuffer> {
        self.authenticator_data.buffer(cx)
    }

    fn GetPublicKey(&self, cx: &mut JSContext) -> Option<RootedTraceableBox<HeapArrayBuffer>> {
        self.public_key.as_ref().map(|key| key.buffer(cx))
    }

    fn GetPublicKeyAlgorithm(&self) -> i32 {
        self.algorithm
    }
}
