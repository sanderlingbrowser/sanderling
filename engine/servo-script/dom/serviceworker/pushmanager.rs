/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::sync::atomic::Ordering;

use dom_struct::dom_struct;
use embedder_traits::{AllowOrDeny, HAS_PUSH, PushAct};
use js::context::JSContext;
use js::rust::{HandleObject, MutableHandleValue};
use parking_lot::Mutex;
use script_bindings::interfaces::PushManagerHelpers;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::{GenericCallback, SendError};
use servo_constellation_traits::service_workers::ServiceWorkerMessage;

use crate::dom::bindings::buffer_source::get_buffer_source_copy;
use crate::dom::bindings::codegen::Bindings::PermissionStatusBinding::{
    PermissionName, PermissionState,
};
use crate::dom::bindings::codegen::Bindings::PushManagerBinding::{
    PushManagerMethods, PushSubscriptionOptionsInit,
};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBufferOrString as Key;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::utils::to_frozen_array;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::permissions::{
    AsyncPermissionRequest, descriptor_permission_state, record_permission_request_result,
    request_permission_to_use_async,
};
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::serviceworkerregistration::ServiceWorkerRegistration;
use crate::dom::window::Window;

/// Added for Sanderling: where a site asks for push messages. The browser has the subscriptions.
///
/// <https://w3c.github.io/push-api/#pushmanager-interface>
#[dom_struct]
pub(crate) struct PushManager {
    reflector_: Reflector,
    registration: Dom<ServiceWorkerRegistration>,
}

impl PushManager {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        registration: &ServiceWorkerRegistration,
    ) -> DomRoot<PushManager> {
        let manager = PushManager {
            reflector_: Reflector::new(),
            registration: Dom::from_ref(registration),
        };
        reflect_dom_object(cx, Box::new(manager), global)
    }

    fn ask_browser(&self, cx: &mut JSContext, promise: &RootedPromise, act: PushAct) {
        let registration = self.registration.registration_id();
        self.global()
            .ask_service_workers_for(cx, promise, EmptyAnswer::Null, |number| {
                ServiceWorkerMessage::Push(number, registration, act)
            });
    }

    /// Asks the user whether the site may show notifications, and then the browser for the
    /// subscription, whatever the user has said. The browser knows that best.
    fn ask_user_first(&self, promise: &RootedPromise, act: PushAct) {
        let global = self.global();
        let waiting = (TrustedPromise::from(promise), Trusted::new(self), act);
        let waiting = Mutex::new(Some(waiting));
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let answer = move |permission: Option<AllowOrDeny>| {
            let Some((promise, manager, act)) = waiting.lock().take() else {
                return;
            };
            task_source.queue(task!(subscribe_to_push: move |cx| {
                let promise = promise.root(cx);
                if let Some(answer) = permission {
                    let global = promise.global();
                    record_permission_request_result(PermissionName::Notifications, &global, answer);
                }
                manager.root().ask_browser(cx, &promise, act);
            }));
        };
        let answer = Arc::new(Mutex::new(answer));
        let later = answer.clone();
        let callback = GenericCallback::new(move |result: Result<AllowOrDeny, SendError>| {
            later.lock()(result.ok())
        });
        let is_asking = callback.is_ok_and(|callback| {
            matches!(
                request_permission_to_use_async(PermissionName::Notifications, &global, callback),
                AsyncPermissionRequest::Prompting
            )
        });
        if !is_asking {
            answer.lock()(None);
        }
    }
}

impl PushManagerHelpers for PushManager {
    /// Whether the browser has a service for push messages. Without one, sites should not see
    /// anything of this, as many take the interfaces for a promise that it works.
    fn is_enabled(_: &mut JSContext, _: HandleObject) -> bool {
        HAS_PUSH.load(Ordering::Relaxed)
    }
}

/// The public key of the site's server.
fn server_key(options: &PushSubscriptionOptionsInit) -> Fallible<Vec<u8>> {
    let key = match &options.applicationServerKey {
        None => {
            let reason = "An applicationServerKey is needed".to_owned();
            return Err(Error::NotSupported(Some(reason)));
        },
        Some(Key::String(text)) => {
            let text = text.to_string();
            sanderling_passkeys::from_base64url(text.trim_end_matches('=')).ok_or_else(|| {
                Error::InvalidCharacter(Some("The applicationServerKey is not base64url".to_owned()))
            })?
        },
        Some(Key::ArrayBuffer(buffer)) => get_buffer_source_copy(buffer.into()),
        Some(Key::ArrayBufferView(view)) => get_buffer_source_copy(view.into()),
    };
    // A point on the curve P-256. The browser looks whether it really is on it.
    if key.len() != 65 || key[0] != 4 {
        let reason = "The applicationServerKey is not a key for P-256".to_owned();
        return Err(Error::InvalidAccess(Some(reason)));
    }
    Ok(key)
}

impl PushManagerMethods<crate::DomTypeHolder> for PushManager {
    /// <https://w3c.github.io/push-api/#dom-pushmanager-supportedcontentencodings>
    fn SupportedContentEncodings(
        cx: &mut JSContext,
        _: &GlobalScope,
        retval: MutableHandleValue,
    ) {
        to_frozen_array(cx, &[DOMString::from("aes128gcm")], retval);
    }

    /// <https://w3c.github.io/push-api/#dom-pushmanager-subscribe>
    fn Subscribe(&self, cx: &mut JSContext, options: &PushSubscriptionOptionsInit) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        // No message goes by without the user seeing something of it, as in other browsers.
        if !options.userVisibleOnly {
            let reason = "Push messages have to be visible: userVisibleOnly has to be true";
            promise.reject_error(cx, Error::NotAllowed(Some(reason.to_owned())));
            return promise;
        }
        let key = match server_key(options) {
            Ok(key) => key,
            Err(error) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        if !self.registration.is_active() {
            let reason = "The registration has no active worker".to_owned();
            promise.reject_error(cx, Error::InvalidState(Some(reason)));
            return promise;
        }
        let act = PushAct::Subscribe(key);
        let state = descriptor_permission_state(PermissionName::Notifications, Some(&global));
        if state == PermissionState::Prompt && global.is::<Window>() {
            self.ask_user_first(&promise, act);
        } else {
            self.ask_browser(cx, &promise, act);
        }
        promise
    }

    /// <https://w3c.github.io/push-api/#dom-pushmanager-getsubscription>
    fn GetSubscription(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        self.ask_browser(cx, &promise, PushAct::Find);
        promise
    }

    /// <https://w3c.github.io/push-api/#dom-pushmanager-permissionstate>
    fn PermissionState(
        &self,
        cx: &mut JSContext,
        options: &PushSubscriptionOptionsInit,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let state = match options.userVisibleOnly {
            true => descriptor_permission_state(PermissionName::Notifications, Some(&global)),
            false => PermissionState::Denied,
        };
        promise.resolve_native(cx, &state);
        promise
    }
}
