/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_base::id::ServiceWorkerRegistrationId;
use servo_constellation_traits::service_workers::{
    ServiceWorkerInfo, ServiceWorkerMessage, ServiceWorkerRegistrationInfo, UpdateViaCache,
};
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::NotificationBinding::{
    GetNotificationOptions, NotificationOptions,
};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerBinding::{
    ServiceWorkerMethods, ServiceWorkerState,
};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerRegistrationBinding::{
    ServiceWorkerRegistrationMethods, ServiceWorkerUpdateViaCache,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::cookiestoremanager::CookieStoreManager;
use crate::dom::eventtarget::EventTarget;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::navigationpreloadmanager::NavigationPreloadManager;
use crate::dom::notification::Notification;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::pushmanager::PushManager;
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

/// What scripts see of a registration. [`GlobalScope::service_worker_registration`] makes sure that
/// there is only one for each registration.
#[dom_struct]
pub(crate) struct ServiceWorkerRegistration {
    eventtarget: EventTarget,
    active: MutNullableDom<ServiceWorker>,
    installing: MutNullableDom<ServiceWorker>,
    waiting: MutNullableDom<ServiceWorker>,
    navigation_preload: MutNullableDom<NavigationPreloadManager>,
    push_manager: MutNullableDom<PushManager>,
    // Each ServiceWorkerRegistration has an associated CookieStoreManager object.
    // https://cookiestore.spec.whatwg.org/#dom-serviceworkerregistration-cookies
    cookie_manager: MutNullableDom<CookieStoreManager>,
    #[no_trace]
    scope: ServoUrl,
    #[no_trace]
    update_via_cache: Cell<UpdateViaCache>,
    #[no_trace]
    registration_id: ServiceWorkerRegistrationId,
}

impl ServiceWorkerRegistration {
    fn new_inherited(info: &ServiceWorkerRegistrationInfo) -> ServiceWorkerRegistration {
        ServiceWorkerRegistration {
            eventtarget: EventTarget::new_inherited(),
            active: MutNullableDom::new(None),
            installing: MutNullableDom::new(None),
            waiting: MutNullableDom::new(None),
            navigation_preload: MutNullableDom::new(None),
            push_manager: MutNullableDom::new(None),
            cookie_manager: MutNullableDom::new(None),
            scope: info.scope.clone(),
            update_via_cache: Cell::new(info.update_via_cache),
            registration_id: info.id,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        info: &ServiceWorkerRegistrationInfo,
    ) -> DomRoot<ServiceWorkerRegistration> {
        reflect_dom_object(
            cx,
            Box::new(ServiceWorkerRegistration::new_inherited(info)),
            global,
        )
    }

    /// <https://w3c.github.io/ServiceWorker/#update-registration-state-algorithm>
    pub(crate) fn set_workers(&self, cx: &mut JSContext, info: &ServiceWorkerRegistrationInfo) {
        let global = self.global();
        let mut set = |slot: &MutNullableDom<ServiceWorker>, info: Option<&ServiceWorkerInfo>| {
            let worker = info.map(|info| global.service_worker(cx, info));
            slot.set(worker.as_deref());
        };
        set(&self.installing, info.installing.as_ref());
        set(&self.waiting, info.waiting.as_ref());
        set(&self.active, info.active.as_ref());
        self.update_via_cache.set(info.update_via_cache);
    }

    pub(crate) fn registration_id(&self) -> ServiceWorkerRegistrationId {
        self.registration_id
    }

    /// <https://cookiestore.spec.whatwg.org/#subscribe>
    pub(crate) fn scope_url(&self) -> &ServoUrl {
        // Let url be registration's scope URL.
        &self.scope
    }

    /// Does this registration have an active worker?
    pub(crate) fn is_active(&self) -> bool {
        self.active.get().is_some()
    }

    /// <https://w3c.github.io/ServiceWorker/#get-newest-worker-algorithm>
    fn newest_worker(&self) -> Option<DomRoot<ServiceWorker>> {
        self.installing
            .get()
            .or_else(|| self.waiting.get())
            .or_else(|| self.active.get())
    }
}

pub(crate) fn longest_prefix_match(stored_scope: &ServoUrl, potential_match: &ServoUrl) -> bool {
    if stored_scope.origin() != potential_match.origin() {
        return false;
    }
    let scope_chars = stored_scope.path().chars();
    let matching_chars = potential_match.path().chars();
    if scope_chars.count() > matching_chars.count() {
        return false;
    }

    stored_scope
        .path()
        .chars()
        .zip(potential_match.path().chars())
        .all(|(scope, matched)| scope == matched)
}

impl ServiceWorkerRegistrationMethods<crate::DomTypeHolder> for ServiceWorkerRegistration {
    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-installing-attribute>
    fn GetInstalling(&self) -> Option<DomRoot<ServiceWorker>> {
        self.installing.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerregistration-update>
    fn Update(&self, cx: &mut JSContext) -> RootedPromise {
        let global = self.global();
        // Step 3. Let newestWorker be the result of running Get Newest Worker algorithm.
        // Step 4. If newestWorker is null, return a promise rejected with an "InvalidStateError".
        // Step 5. If this's relevant global object is a ServiceWorkerGlobalScope object, and its
        // associated service worker's state is "installing", return a promise rejected with an
        // "InvalidStateError" DOMException.
        let is_installing = global
            .downcast::<ServiceWorkerGlobalScope>()
            .and_then(|scope| scope.own_worker())
            .is_some_and(|worker| worker.State() == ServiceWorkerState::Installing);
        if is_installing || self.newest_worker().is_none() {
            let promise = Promise::new(cx, &global);
            promise.reject_error(
                cx,
                Error::InvalidState(Some("There is no worker to update".into())),
            );
            return promise;
        }
        global.ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
            ServiceWorkerMessage::Update(number, self.registration_id)
        })
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerregistration-unregister>
    fn Unregister(&self, cx: &mut JSContext) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Boolean, |number| {
                ServiceWorkerMessage::Unregister(number, self.registration_id)
            })
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-active-attribute>
    fn GetActive(&self) -> Option<DomRoot<ServiceWorker>> {
        self.active.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-waiting-attribute>
    fn GetWaiting(&self) -> Option<DomRoot<ServiceWorker>> {
        self.waiting.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-scope-attribute>
    fn Scope(&self) -> USVString {
        USVString(self.scope.as_str().to_owned())
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-updateviacache>
    fn UpdateViaCache(&self) -> ServiceWorkerUpdateViaCache {
        match self.update_via_cache.get() {
            UpdateViaCache::Imports => ServiceWorkerUpdateViaCache::Imports,
            UpdateViaCache::All => ServiceWorkerUpdateViaCache::All,
            UpdateViaCache::None => ServiceWorkerUpdateViaCache::None,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-registration-navigationpreload>
    fn NavigationPreload(&self, cx: &mut JSContext) -> DomRoot<NavigationPreloadManager> {
        self.navigation_preload
            .or_init(|| NavigationPreloadManager::new(cx, &self.global(), self))
    }

    /// <https://w3c.github.io/push-api/#dom-serviceworkerregistration-pushmanager>
    fn PushManager(&self, cx: &mut JSContext) -> DomRoot<PushManager> {
        self.push_manager
            .or_init(|| PushManager::new(cx, &self.global(), self))
    }

    /// <https://cookiestore.spec.whatwg.org/#dom-serviceworkerregistration-cookies>
    fn Cookies(&self, cx: &mut JSContext) -> DomRoot<CookieStoreManager> {
        // The cookies getter steps are to return this's associated
        // CookieStoreManager object.
        self.cookie_manager
            .or_init(|| CookieStoreManager::new(cx, &self.global(), self))
    }

    /// <https://notifications.spec.whatwg.org/#dom-serviceworkerregistration-shownotification>
    fn ShowNotification(
        &self,
        cx: &mut JSContext,
        title: DOMString,
        options: &NotificationOptions,
    ) -> RootedPromise {
        let global = self.global();
        // Step 3. If this's service worker registration's active worker is null, then reject
        // promise with a TypeError and return promise.
        if !self.is_active() {
            let promise = Promise::new(cx, &global);
            let error = c"The registration has no active worker".to_owned();
            promise.reject_error(cx, Error::Type(error));
            return promise;
        }
        Notification::show_for_service_worker(cx, &global, self.registration_id, title, options)
    }

    /// <https://notifications.spec.whatwg.org/#dom-serviceworkerregistration-getnotifications>
    fn GetNotifications(
        &self,
        cx: &mut JSContext,
        filter: &GetNotificationOptions,
    ) -> RootedPromise {
        self.global()
            .ask_service_workers(cx, EmptyAnswer::Undefined, |number| {
                let tag = filter.tag.to_string();
                ServiceWorkerMessage::GetNotifications(number, self.registration_id, tag)
            })
    }

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerregistration-onupdatefound
    event_handler!(updatefound, GetOnupdatefound, SetOnupdatefound);
}
