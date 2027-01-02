/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use embedder_traits::frame_features::FrameFeature;
use js::realm::CurrentRealm;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    DocumentMethods, DocumentVisibilityState,
};
use crate::dom::bindings::codegen::Bindings::WakeLockBinding::{WakeLockMethods, WakeLockType};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::wakelock::wakelocksentinel::WakeLockSentinel;

/// <https://w3c.github.io/screen-wake-lock/#the-wakelock-interface>
#[dom_struct]
pub(crate) struct WakeLock {
    reflector_: Reflector,
}

impl WakeLock {
    pub(crate) fn new_inherited() -> Self {
        Self {
            reflector_: Reflector::new(),
        }
    }

    pub(crate) fn new(cx: &mut js::context::JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::new_inherited()), global)
    }
}

impl WakeLockMethods<crate::DomTypeHolder> for WakeLock {
    /// <https://w3c.github.io/screen-wake-lock/#the-request-method>
    fn Request(&self, cx: &mut CurrentRealm, type_: WakeLockType) -> RootedPromise {
        let global = GlobalScope::from_current_realm(cx);
        let promise = Promise::new_in_realm(cx);

        // Step 1. Let document be this's relevant global object's associated Document.
        let document = global.as_window().Document();

        // Step 2. If document is not fully active, reject with NotAllowedError.
        if !document.is_fully_active() {
            promise.reject_error(cx, Error::NotAllowed(Some(
                        "Failed to execute 'request' on 'WakeLock': The requesting page is not fully active."
                        .to_string())));
            return promise;
        }

        // Step 3. If document's visibility state is "hidden", reject with NotAllowedError.
        if document.VisibilityState() == DocumentVisibilityState::Hidden {
            promise.reject_error(cx, Error::NotAllowed(Some(
                        "Failed to execute 'request' on 'WakeLock': The requesting page is not visible."
                        .to_string()
                        )));
            return promise;
        }

        // Step 4. Obtain permission for "screen-wake-lock".
        // <https://w3c.github.io/screen-wake-lock/#dfn-obtain-permission>
        // Sanderling: pages get it without a question, as in other browsers, and frames of other
        // sites if the page says so.
        if !document.allows(FrameFeature::ScreenWakeLock) {
            let message = "Failed to execute 'request' on 'WakeLock': Not allowed in this frame.";
            promise.reject_error(cx, Error::NotAllowed(Some(message.to_string())));
            return promise;
        }

        let sentinel = WakeLockSentinel::new(cx, &global, type_);
        document.hold_wake_lock(&sentinel);
        promise.resolve_native(cx, &sentinel);
        promise
    }
}
