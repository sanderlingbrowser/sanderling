/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use script_bindings::codegen::GenericBindings::CredentialsContainerBinding::{
    CredentialCreationOptions, CredentialMediationRequirement, CredentialRequestOptions,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::abortsignal::AbortSignal;
use crate::dom::bindings::codegen::Bindings::AbortSignalBinding::AbortSignalMethods;
use crate::dom::bindings::codegen::Bindings::CredentialsContainerBinding::CredentialsContainerMethods;
use crate::dom::bindings::codegen::DomTypeHolder::DomTypeHolder;
use crate::dom::bindings::root::DomRoot;
use crate::dom::credentialmanagement::credential::Credential;
use crate::dom::globalscope::GlobalScope;
use crate::dom::passkeys;
use crate::dom::promise::{Promise, RootedPromise};

/// Added for Sanderling: a page can say why it has given up.
fn reject_as_aborted(cx: &mut JSContext, promise: &RootedPromise, signal: &AbortSignal) {
    rooted!(&in(cx) let mut reason = UndefinedValue());
    signal.Reason(reason.handle_mut());
    promise.reject(cx, reason.handle());
}

#[dom_struct]
pub(crate) struct CredentialsContainer {
    reflector_: Reflector,
}

impl CredentialsContainer {
    pub(crate) fn new_inherited() -> CredentialsContainer {
        CredentialsContainer {
            reflector_: Reflector::new(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<CredentialsContainer> {
        reflect_dom_object(cx, Box::new(CredentialsContainer::new_inherited()), global)
    }

    /// <https://www.w3.org/TR/credential-management-1/#abstract-opdef-request-a-credential>
    fn request_credential(
        &self,
        cx: &mut CurrentRealm,
        options: &CredentialRequestOptions<DomTypeHolder>,
    ) -> Fallible<RootedPromise> {
        // Step 1. Let settings be the current settings object.
        let global = GlobalScope::from_current_realm(cx);
        // Step 2. Assert: settings is a secure context.
        assert!(global.is_secure_context());
        // Step 3. Let document be settings’s relevant global object's associated Document.
        let document = global.as_window().Document();

        let promise = Promise::new_in_realm(cx);
        // Step 4. If document is not fully active, then return a promise rejected with an "InvalidStateError" DOMException.
        if !document.is_fully_active() {
            promise.reject_error(cx, Error::InvalidState(None));
            return Ok(promise);
        }
        // Step 5. If options.signal is aborted, then return a promise rejected with options.signal’s abort reason.
        if options.signal.as_ref().is_some_and(|s| s.aborted()) {
            let signal = options.signal.as_ref();
            reject_as_aborted(cx, &promise, signal.expect("it was just there"));
            return Ok(promise);
        }
        // Added for Sanderling.
        if let Some(public_key) = &options.publicKey &&
            options.mediation != CredentialMediationRequirement::Conditional
        {
            match passkeys::use_request(&global, public_key) {
                Ok(request) => passkeys::ask(
                    cx,
                    global.as_window(),
                    &promise,
                    options.signal.as_deref(),
                    request,
                    false,
                ),
                Err(error) => promise.reject_error(cx, error),
            }
            return Ok(promise);
        }
        promise.reject_error(cx, Error::NotSupported(None));
        Ok(promise)
    }

    /// <https://www.w3.org/TR/credential-management-1/#abstract-opdef-store-a-credential>
    fn store_credential(
        &self,
        cx: &mut CurrentRealm,
        _credential: &Credential,
    ) -> Fallible<RootedPromise> {
        // Step 1. Let settings be the current settings object.
        let global = GlobalScope::from_current_realm(cx);
        // Step 2. Assert: settings is a secure context.
        assert!(global.is_secure_context());

        let promise = Promise::new_in_realm(cx);
        // Step 3. If settings’s relevant global object's associated Document is not fully active, then return a promise rejected with an "InvalidStateError" DOMException.
        if !global.as_window().Document().is_fully_active() {
            promise.reject_error(cx, Error::InvalidState(None));
            return Ok(promise);
        }
        promise.reject_error(cx, Error::NotSupported(None));
        Ok(promise)
    }

    /// <https://www.w3.org/TR/credential-management-1/#abstract-opdef-create-a-credential>
    fn create_credential(
        &self,
        cx: &mut CurrentRealm,
        options: &CredentialCreationOptions<DomTypeHolder>,
    ) -> Fallible<RootedPromise> {
        // Step 1. Let settings be the current settings object.
        let global = GlobalScope::from_current_realm(cx);
        // Step 2. Assert: settings is a secure context.
        assert!(global.is_secure_context());
        // Step 3. Let global be settings’ global object.
        // Step 4. Let document be the relevant global object’s associated Document.
        let document = global.as_window().Document();

        let promise = Promise::new_in_realm(cx);
        // Step 5. If document is not fully active, then return a promise rejected with an "InvalidStateError" DOMException.
        if !document.is_fully_active() {
            promise.reject_error(cx, Error::InvalidState(None));
            return Ok(promise);
        }
        // Added for Sanderling.
        if let Some(signal) = options.signal.as_ref().filter(|signal| signal.aborted()) {
            reject_as_aborted(cx, &promise, signal);
            return Ok(promise);
        }
        if let Some(public_key) = &options.publicKey &&
            options.mediation != CredentialMediationRequirement::Conditional
        {
            let extensions = public_key.extensions.as_ref();
            let wants_properties =
                extensions.is_some_and(|extensions| extensions.credProps == Some(true));
            match passkeys::create_request(&global, public_key) {
                Ok(request) => passkeys::ask(
                    cx,
                    global.as_window(),
                    &promise,
                    options.signal.as_deref(),
                    request,
                    wants_properties,
                ),
                Err(error) => promise.reject_error(cx, error),
            }
            return Ok(promise);
        }
        promise.reject_error(cx, Error::NotSupported(None));
        Ok(promise)
    }
}

impl CredentialsContainerMethods<DomTypeHolder> for CredentialsContainer {
    /// <https://www.w3.org/TR/credential-management-1/#dom-credentialscontainer-get>
    fn Get(
        &self,
        cx: &mut CurrentRealm,
        options: &CredentialRequestOptions<DomTypeHolder>,
    ) -> Fallible<RootedPromise> {
        self.request_credential(cx, options)
    }

    /// <https://www.w3.org/TR/credential-management-1/#dom-credentialscontainer-store>
    fn Store(&self, cx: &mut CurrentRealm, credential: &Credential) -> Fallible<RootedPromise> {
        self.store_credential(cx, credential)
    }

    /// <https://www.w3.org/TR/credential-management-1/#dom-credentialscontainer-create>
    fn Create(
        &self,
        cx: &mut CurrentRealm,
        options: &CredentialCreationOptions<DomTypeHolder>,
    ) -> Fallible<RootedPromise> {
        self.create_credential(cx, options)
    }

    /// <https://www.w3.org/TR/credential-management-1/#dom-credentialscontainer-preventsilentaccess>
    fn PreventSilentAccess(&self, cx: &mut CurrentRealm) -> Fallible<RootedPromise> {
        let promise = Promise::new_in_realm(cx);
        // Changed for Sanderling: nothing is ever silent. Sites call this when someone signs out.
        promise.resolve_native(cx, &());
        Ok(promise)
    }
}
