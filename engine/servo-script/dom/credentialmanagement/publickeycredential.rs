/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://www.w3.org/TR/webauthn-3/#iface-pkcredential>

use dom_struct::dom_struct;
use embedder_traits::EmbedderMsg;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::gc::MutableHandleObject;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::typedarray::HeapArrayBuffer;
use sanderling_passkeys::{Answer, AnswerKind, from_base64url};
use script_bindings::inheritance::Castable;
use script_bindings::record::Record;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::str::USVString;
use script_bindings::trace::RootedTraceableBox;
use servo_base::generic_channel::GenericCallback;

use crate::dom::authenticatorassertionresponse::AuthenticatorAssertionResponse;
use crate::dom::authenticatorattestationresponse::AuthenticatorAttestationResponse;
use crate::dom::authenticatorresponse::{AuthenticatorResponse, Bytes};
use crate::dom::bindings::codegen::Bindings::PublicKeyCredentialBinding::{
    AuthenticationExtensionsClientInputs, AuthenticationExtensionsClientOutputs,
    AuthenticationResponseJSON, AuthenticatorSelectionCriteria, CredentialPropertiesOutput,
    PublicKeyCredentialCreationOptions, PublicKeyCredentialCreationOptionsJSON,
    PublicKeyCredentialDescriptor, PublicKeyCredentialDescriptorJSON, PublicKeyCredentialMethods,
    PublicKeyCredentialParameters, PublicKeyCredentialRequestOptions,
    PublicKeyCredentialRequestOptionsJSON, PublicKeyCredentialRpEntity,
    PublicKeyCredentialUserEntity, RegistrationResponseJSON,
};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::TrustedPromise;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::credential::Credential;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct PublicKeyCredential {
    credential: Credential,
    id: Bytes,
    response: Dom<AuthenticatorResponse>,
    is_own_device: Option<bool>,
    is_for_app_id: Option<bool>,
    /// None when the page has not asked, and empty when nobody knows.
    is_discoverable: Option<Option<bool>>,
}

impl PublicKeyCredential {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        answer: Answer,
        wants_properties: bool,
        has_app_id: bool,
    ) -> DomRoot<Self> {
        let (mut is_for_app_id, mut discoverable) = (None, None);
        let response = match answer.kind {
            AnswerKind::Created {
                attestation,
                transports,
                is_discoverable,
            } => {
                discoverable = wants_properties.then_some(is_discoverable);
                DomRoot::upcast(AuthenticatorAttestationResponse::new(
                    cx,
                    global,
                    answer.client_data,
                    attestation,
                    answer.authenticator_data,
                    transports,
                ))
            },
            AnswerKind::Used {
                signature,
                user_id,
                is_for_app_id: is_for_it,
            } => {
                is_for_app_id = has_app_id.then_some(is_for_it);
                DomRoot::upcast(AuthenticatorAssertionResponse::new(
                    cx,
                    global,
                    answer.client_data,
                    answer.authenticator_data,
                    signature,
                    user_id,
                ))
            },
        };
        let id = Bytes::new(answer.id);
        let credential = Self {
            credential: Credential::new_inherited(
                USVString(id.as_text()),
                DOMString::from_static("public-key"),
            ),
            id,
            response: Dom::from_ref(&*response),
            is_own_device: answer.is_own_device,
            is_for_app_id,
            is_discoverable: discoverable,
        };
        reflect_dom_object(cx, Box::new(credential), global)
    }
}

impl PublicKeyCredentialMethods<crate::DomTypeHolder> for PublicKeyCredential {
    fn RawId(&self, cx: &mut JSContext) -> RootedTraceableBox<HeapArrayBuffer> {
        self.id.buffer(cx)
    }

    fn Response(&self) -> DomRoot<AuthenticatorResponse> {
        DomRoot::from_ref(&self.response)
    }

    fn GetAuthenticatorAttachment(&self) -> Option<DOMString> {
        self.is_own_device.map(|is_own| {
            DOMString::from_static(if is_own { "platform" } else { "cross-platform" })
        })
    }

    fn GetClientExtensionResults(&self) -> AuthenticationExtensionsClientOutputs {
        AuthenticationExtensionsClientOutputs {
            appid: self.is_for_app_id,
            credProps: self
                .is_discoverable
                .map(|is_discoverable| CredentialPropertiesOutput {
                    rk: is_discoverable,
                }),
        }
    }

    /// Passkeys among the suggestions of a text field. That needs a list of our own.
    fn IsConditionalMediationAvailable(realm: &mut CurrentRealm, _: &Window) -> RootedPromise {
        let promise = Promise::new_in_realm(realm);
        promise.resolve_native(realm, &false);
        promise
    }

    fn IsUserVerifyingPlatformAuthenticatorAvailable(
        realm: &mut CurrentRealm,
        global: &Window,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(realm);
        let task_source = global
            .as_global_scope()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let mut trusted = Some(TrustedPromise::from(&promise));
        let callback = GenericCallback::new(move |answer: Result<bool, _>| {
            let Some(promise) = trusted.take() else {
                return;
            };
            let has_one = answer.unwrap_or(false);
            task_source.queue(task!(has_own_passkey_device: move |cx| {
                promise.root(cx).resolve_native(cx, &has_one);
            }));
        });
        global.send_to_embedder(EmbedderMsg::HasOwnPasskeyDevice(
            global.webview_id(),
            callback.expect("Could not create a callback"),
        ));
        promise
    }

    fn GetClientCapabilities(realm: &mut CurrentRealm, _: &Window) -> RootedPromise {
        let mut capabilities = Record::new();
        for (name, is_there) in [
            ("conditionalCreate", false),
            ("conditionalGet", false),
            ("extension:appid", true),
            ("extension:credProps", true),
            ("hybridTransport", true),
            ("passkeyPlatformAuthenticator", true),
            ("relatedOrigins", false),
            ("signalAllAcceptedCredentials", false),
            ("signalCurrentUserDetails", false),
            ("signalUnknownCredential", false),
        ] {
            capabilities.insert(DOMString::from_static(name), is_there);
        }
        let promise = Promise::new_in_realm(realm);
        promise.resolve_native(realm, &capabilities);
        promise
    }

    fn ToJSON(&self, cx: &mut JSContext, mut result: MutableHandleObject) {
        rooted!(&in(cx) let mut value = UndefinedValue());
        let id = || DOMString::from(self.id.as_text());
        let attachment = self.GetAuthenticatorAttachment();
        let results = self.GetClientExtensionResults();
        let kind = DOMString::from_static("public-key");
        if let Some(response) = self
            .response
            .downcast::<AuthenticatorAttestationResponse>()
        {
            let json = RegistrationResponseJSON {
                id: id(),
                rawId: id(),
                response: response.to_json(),
                authenticatorAttachment: attachment,
                clientExtensionResults: results,
                type_: kind,
            };
            json.to_jsval(cx, value.handle_mut());
        } else if let Some(response) = self.response.downcast::<AuthenticatorAssertionResponse>() {
            let json = AuthenticationResponseJSON {
                id: id(),
                rawId: id(),
                response: response.to_json(),
                authenticatorAttachment: attachment,
                clientExtensionResults: results,
                type_: kind,
            };
            json.to_jsval(cx, value.handle_mut());
        }
        result.set(value.to_object());
    }

    fn ParseCreationOptionsFromJSON(
        cx: &mut JSContext,
        _: &Window,
        options: &PublicKeyCredentialCreationOptionsJSON,
    ) -> Fallible<RootedTraceableBox<PublicKeyCredentialCreationOptions>> {
        Ok(RootedTraceableBox::new(PublicKeyCredentialCreationOptions {
            rp: PublicKeyCredentialRpEntity {
                name: options.rp.name.clone(),
                id: options.rp.id.clone(),
            },
            user: PublicKeyCredentialUserEntity {
                name: options.user.name.clone(),
                id: bytes(cx, &options.user.id)?,
                displayName: options.user.displayName.clone(),
            },
            challenge: bytes(cx, &options.challenge)?,
            pubKeyCredParams: options
                .pubKeyCredParams
                .iter()
                .map(|kind| PublicKeyCredentialParameters {
                    type_: kind.type_.clone(),
                    alg: kind.alg,
                })
                .collect(),
            timeout: options.timeout,
            excludeCredentials: descriptors(cx, options.excludeCredentials.as_deref())?,
            authenticatorSelection: options.authenticatorSelection.as_ref().map(|selection| {
                AuthenticatorSelectionCriteria {
                    authenticatorAttachment: selection.authenticatorAttachment.clone(),
                    residentKey: selection.residentKey.clone(),
                    requireResidentKey: selection.requireResidentKey,
                    userVerification: selection.userVerification.clone(),
                }
            }),
            attestation: options.attestation.clone(),
            extensions: options.extensions.as_ref().map(copy_extensions),
        }))
    }

    fn ParseRequestOptionsFromJSON(
        cx: &mut JSContext,
        _: &Window,
        options: &PublicKeyCredentialRequestOptionsJSON,
    ) -> Fallible<RootedTraceableBox<PublicKeyCredentialRequestOptions>> {
        Ok(RootedTraceableBox::new(PublicKeyCredentialRequestOptions {
            challenge: bytes(cx, &options.challenge)?,
            timeout: options.timeout,
            rpId: options.rpId.as_ref().map(|site| USVString(site.to_string())),
            allowCredentials: descriptors(cx, options.allowCredentials.as_deref())?,
            userVerification: options.userVerification.clone(),
            extensions: options.extensions.as_ref().map(copy_extensions),
        }))
    }
}

fn copy_extensions(
    extensions: &AuthenticationExtensionsClientInputs,
) -> AuthenticationExtensionsClientInputs {
    AuthenticationExtensionsClientInputs {
        appid: extensions.appid.clone(),
        credProps: extensions.credProps,
    }
}

fn bytes(cx: &mut JSContext, text: &DOMString) -> Fallible<ArrayBufferViewOrArrayBuffer> {
    let bytes = from_base64url(&text.to_string())
        .ok_or_else(|| Error::Encoding(Some("Not base64url".to_owned())))?;
    let buffer = Bytes::new(bytes).buffer(cx);
    Ok(ArrayBufferViewOrArrayBuffer::ArrayBuffer(buffer))
}

fn descriptors(
    cx: &mut JSContext,
    descriptors: Option<&[PublicKeyCredentialDescriptorJSON]>,
) -> Fallible<Option<Vec<PublicKeyCredentialDescriptor>>> {
    let Some(descriptors) = descriptors else {
        return Ok(None);
    };
    let descriptors = descriptors.iter().map(|descriptor| {
        Ok(PublicKeyCredentialDescriptor {
            type_: descriptor.type_.clone(),
            id: bytes(cx, &descriptor.id)?,
            transports: descriptor.transports.clone(),
        })
    });
    descriptors.collect::<Fallible<Vec<_>>>().map(Some)
}
