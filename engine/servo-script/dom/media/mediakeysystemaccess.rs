/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: <https://w3c.github.io/encrypted-media/>. There are no key systems on
//! purpose: the usual ones are closed programs. Pages get the refusal that the standard has for
//! that, and most then say so themselves.

use dom_struct::dom_struct;
use embedder_traits::EmbedderMsg;
use js::realm::CurrentRealm;
use script_bindings::reflector::Reflector;

use crate::dom::bindings::codegen::Bindings::EncryptedMediaBinding::{
    MediaKeySystemAccessMethods, MediaKeySystemConfiguration,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::str::DOMString;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;

fn no_key_systems() -> Error {
    // The words of Chromium. There are pages that look for them.
    Error::NotSupported(Some("Unsupported keySystem or supportedConfigurations.".into()))
}

/// <https://w3c.github.io/encrypted-media/#navigator-extension:-requestmediakeysystemaccess()>
pub(crate) fn request(
    cx: &mut CurrentRealm,
    window: &Window,
    key_system: DOMString,
    configurations: Vec<MediaKeySystemConfiguration>,
) -> RootedPromise {
    let promise = Promise::new_in_realm(cx);
    // Step 1. If keySystem is the empty string, return a promise rejected with a newly created
    // TypeError.
    if key_system.is_empty() {
        promise.reject_error(cx, Error::Type(c"The keySystem is empty".into()));
        return promise;
    }
    // Step 2. The same if supportedConfigurations is empty.
    if configurations.is_empty() {
        promise.reject_error(cx, Error::Type(c"The supportedConfigurations are empty".into()));
        return promise;
    }
    let document = window.Document();
    if document.is_fully_active() && document.note_key_systems() {
        window.send_to_embedder(EmbedderMsg::ProtectedMedia(window.webview_id(), false));
    }
    // Step 6.1. If keySystem is not one of the Key Systems supported by the user agent, reject
    // promise with a NotSupportedError.
    promise.reject_error(cx, no_key_systems());
    promise
}

/// <https://w3c.github.io/encrypted-media/#mediakeysystemaccess-interface>
///
/// Nobody ever gets one.
#[dom_struct]
pub(crate) struct MediaKeySystemAccess {
    reflector_: Reflector,
}

impl MediaKeySystemAccessMethods<crate::DomTypeHolder> for MediaKeySystemAccess {
    fn KeySystem(&self) -> DOMString {
        DOMString::new()
    }

    fn GetConfiguration(&self) -> MediaKeySystemConfiguration {
        MediaKeySystemConfiguration::empty()
    }

    fn CreateMediaKeys(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        promise.reject_error(cx, no_key_systems());
        promise
    }
}
