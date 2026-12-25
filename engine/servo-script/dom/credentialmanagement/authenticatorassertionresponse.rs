/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://www.w3.org/TR/webauthn-3/#iface-authenticatorassertionresponse>

use dom_struct::dom_struct;
use js::context::JSContext;
use js::typedarray::HeapArrayBuffer;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::trace::RootedTraceableBox;

use crate::dom::authenticatorresponse::{AuthenticatorResponse, Bytes};
use crate::dom::bindings::codegen::Bindings::PublicKeyCredentialBinding::{
    AuthenticatorAssertionResponseJSON, AuthenticatorAssertionResponseMethods,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct AuthenticatorAssertionResponse {
    response: AuthenticatorResponse,
    authenticator_data: Bytes,
    signature: Bytes,
    user_id: Option<Bytes>,
}

impl AuthenticatorAssertionResponse {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        client_data: Vec<u8>,
        authenticator_data: Vec<u8>,
        signature: Vec<u8>,
        user_id: Option<Vec<u8>>,
    ) -> DomRoot<Self> {
        let response = Self {
            response: AuthenticatorResponse::new_inherited(client_data),
            authenticator_data: Bytes::new(authenticator_data),
            signature: Bytes::new(signature),
            user_id: user_id.map(Bytes::new),
        };
        reflect_dom_object(cx, Box::new(response), global)
    }

    pub(crate) fn to_json(&self) -> AuthenticatorAssertionResponseJSON {
        let client_data = self.upcast::<AuthenticatorResponse>().client_data();
        AuthenticatorAssertionResponseJSON {
            clientDataJSON: client_data.as_text().into(),
            authenticatorData: self.authenticator_data.as_text().into(),
            signature: self.signature.as_text().into(),
            userHandle: self.user_id.as_ref().map(|id| id.as_text().into()),
        }
    }
}

impl AuthenticatorAssertionResponseMethods<crate::DomTypeHolder>
    for AuthenticatorAssertionResponse
{
    fn AuthenticatorData(&self, cx: &mut JSContext) -> RootedTraceableBox<HeapArrayBuffer> {
        self.authenticator_data.buffer(cx)
    }

    fn Signature(&self, cx: &mut JSContext) -> RootedTraceableBox<HeapArrayBuffer> {
        self.signature.buffer(cx)
    }

    fn GetUserHandle(&self, cx: &mut JSContext) -> Option<RootedTraceableBox<HeapArrayBuffer>> {
        self.user_id.as_ref().map(|id| id.buffer(cx))
    }
}
