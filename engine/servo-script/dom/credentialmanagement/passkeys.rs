/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: asks the browser to make or use a passkey. The browser checks all that
//! counts for safety once more, because a page process may have been taken over.

use embedder_traits::EmbedderMsg;
use js::context::JSContext;
use sanderling_passkeys::{
    Answer, Attestation, Create, Device, Kind, Known, Need, Refusal, Request,
};
use script_bindings::inheritance::Castable;
use servo_base::generic_channel::GenericCallback;
use servo_url::{Host, ImmutableOrigin};

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::buffer_source::get_buffer_source_copy;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::PublicKeyCredentialBinding::{
    PublicKeyCredentialCreationOptions, PublicKeyCredentialDescriptor,
    PublicKeyCredentialRequestOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::get_registrable_domain_suffix_of_or_is_equal_to;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::RootedPromise;
use crate::dom::publickeycredential::PublicKeyCredential;
use crate::dom::window::Window;

/// <https://www.w3.org/TR/webauthn-3/#sctn-createCredential>
pub(crate) fn create_request(
    global: &GlobalScope,
    options: &PublicKeyCredentialCreationOptions,
) -> Fallible<Request> {
    let user_id = get_buffer_source_copy((&options.user.id).into());
    if !(1..=64).contains(&user_id.len()) {
        return Err(Error::Type(c"user.id must have 1 to 64 bytes".to_owned()));
    }
    let site = site(global, options.rp.id.as_ref().map(|id| id.to_string()))?;
    let mut algorithms: Vec<_> = options
        .pubKeyCredParams
        .iter()
        .filter(|kind| kind.type_ == "public-key")
        .map(|kind| kind.alg)
        .collect();
    if options.pubKeyCredParams.is_empty() {
        // ES256 and RS256.
        algorithms = vec![-7, -257];
    } else if algorithms.is_empty() {
        return Err(Error::NotSupported(None));
    }
    let selection = options.authenticatorSelection.as_ref();
    let device = selection.and_then(|selection| selection.authenticatorAttachment.as_ref());
    let needs_key = selection.is_some_and(|selection| selection.requireResidentKey);
    let discoverable = selection.and_then(|selection| selection.residentKey.as_ref());
    let create = Create {
        site_name: options.rp.name.to_string(),
        user_id,
        user_name: options.user.name.to_string(),
        display_name: options.user.displayName.to_string(),
        algorithms,
        excluded: known(options.excludeCredentials.as_deref()),
        device: match device {
            Some(device) if *device == "platform" => Device::Own,
            Some(device) if *device == "cross-platform" => Device::Other,
            _ => Device::Any,
        },
        discoverable: match discoverable {
            Some(discoverable) if *discoverable == "required" => Need::Required,
            Some(discoverable) if *discoverable == "preferred" => Need::Preferred,
            Some(discoverable) if *discoverable == "discouraged" => Need::Discouraged,
            _ if needs_key => Need::Required,
            _ => Need::Discouraged,
        },
        attestation: if options.attestation == "indirect" {
            Attestation::Indirect
        } else if options.attestation == "direct" || options.attestation == "enterprise" {
            Attestation::Direct
        } else {
            Attestation::None
        },
    };
    Ok(Request {
        site,
        challenge: get_buffer_source_copy((&options.challenge).into()),
        timeout: timeout(options.timeout),
        verification: selection.map_or(Need::Preferred, |selection| {
            verification(&selection.userVerification)
        }),
        kind: Kind::Create(Box::new(create)),
    })
}

/// <https://www.w3.org/TR/webauthn-3/#sctn-getAssertion>
pub(crate) fn use_request(
    global: &GlobalScope,
    options: &PublicKeyCredentialRequestOptions,
) -> Fallible<Request> {
    let extensions = options.extensions.as_ref();
    let app_id = extensions.and_then(|extensions| extensions.appid.as_ref());
    let allowed = known(options.allowCredentials.as_deref());
    if allowed.is_empty() && options.allowCredentials.as_ref().is_some_and(|all| !all.is_empty()) {
        return Err(Error::NotAllowed(None));
    }
    Ok(Request {
        site: site(global, options.rpId.as_ref().map(|id| id.0.clone()))?,
        challenge: get_buffer_source_copy((&options.challenge).into()),
        timeout: timeout(options.timeout),
        verification: verification(&options.userVerification),
        kind: Kind::Use {
            allowed,
            app_id: app_id.map(|id| id.0.clone()),
        },
    })
}

/// Settles the promise with a credential, or an error.
pub(crate) fn ask(
    cx: &mut JSContext,
    window: &Window,
    promise: &RootedPromise,
    signal: Option<&AbortSignal>,
    request: Request,
    wants_properties: bool,
) {
    // As in Chromium. Otherwise a page in the background could surprise the person.
    if !window.Document().HasFocus() {
        promise.reject_error(
            cx,
            Error::NotAllowed(Some("The document is not focused".to_owned())),
        );
        return;
    }
    let has_app_id = matches!(&request.kind, Kind::Use { app_id: Some(_), .. });
    let global = window.as_global_scope();
    let task_source = global
        .task_manager()
        .dom_manipulation_task_source()
        .to_sendable();
    let trusted_window = Trusted::new(window);
    let mut trusted = Some(TrustedPromise::from(promise));
    let callback = GenericCallback::new(move |answer: Result<Result<Answer, Refusal>, _>| {
        let Some(promise) = trusted.take() else {
            return;
        };
        let answer = answer.unwrap_or(Err(Refusal::Unknown));
        let window = trusted_window.clone();
        task_source.queue(task!(passkey_answer: move |cx| {
            let promise = promise.root(cx);
            // The page may have cancelled it.
            if !promise.is_pending() {
                return;
            }
            match answer {
                Ok(answer) => {
                    let credential =
                        PublicKeyCredential::new(cx, window.root().as_global_scope(), answer, wants_properties, has_app_id);
                    promise.resolve_native(cx, &credential);
                },
                Err(refusal) => promise.reject_error(cx, error(refusal)),
            }
        }));
    });
    if let Some(signal) = signal {
        signal.add(&AbortAlgorithm::Passkey(promise.to_traced()));
    }
    window.send_to_embedder(EmbedderMsg::Passkey(
        window.webview_id(),
        global.origin().immutable().clone(),
        Box::new(request),
        callback.expect("Could not create a callback"),
    ));
}

pub(crate) fn cancel(global: &GlobalScope) {
    if let Some(window) = global.downcast::<Window>() {
        window.send_to_embedder(EmbedderMsg::CancelPasskey(window.webview_id()));
    }
}

fn error(refusal: Refusal) -> Error {
    match refusal {
        Refusal::NotAllowed => Error::NotAllowed(Some(
            "The operation either timed out or was not allowed".to_owned(),
        )),
        Refusal::InvalidState => Error::InvalidState(None),
        Refusal::Constraint => Error::Constraint(None),
        Refusal::NotSupported => Error::NotSupported(None),
        Refusal::Security => Error::Security(None),
        Refusal::Operation => Error::Operation(Some("A request is already pending".to_owned())),
        Refusal::Unknown => Error::NotReadable(None),
    }
}

/// The site that passkeys are for: that of the page, or one above it.
fn site(global: &GlobalScope, wanted: Option<String>) -> Fallible<String> {
    let origin = global.origin().immutable().clone();
    let ImmutableOrigin::Tuple(_, Host::Domain(host), _) = origin else {
        return Err(Error::Security(Some(
            "Passkeys need a site with a name".to_owned(),
        )));
    };
    let wanted = wanted.unwrap_or_else(|| host.clone());
    get_registrable_domain_suffix_of_or_is_equal_to(&wanted, Host::Domain(host.clone()))
        .map(|site| site.to_string())
        .ok_or_else(|| Error::Security(Some("The page does not belong to this site".to_owned())))
}

fn known(descriptors: Option<&[PublicKeyCredentialDescriptor]>) -> Vec<Known> {
    let descriptors = descriptors.unwrap_or_default().iter();
    let descriptors = descriptors.filter(|descriptor| descriptor.type_ == "public-key");
    descriptors
        .map(|descriptor| {
            let transports = descriptor.transports.iter().flatten();
            Known {
                id: get_buffer_source_copy((&descriptor.id).into()),
                transports: transports.map(|transport| transport.to_string()).collect(),
            }
        })
        .collect()
}

/// Five minutes if the page does not say, and never too short for someone who needs time.
fn timeout(wanted: Option<u32>) -> u32 {
    wanted.map_or(300_000, |wanted| wanted.clamp(30_000, 600_000))
}

fn verification(wanted: &DOMString) -> Need {
    if *wanted == "required" {
        Need::Required
    } else if *wanted == "discouraged" {
        Need::Discouraged
    } else {
        Need::Preferred
    }
}
