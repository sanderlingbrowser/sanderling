/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use dom_struct::dom_struct;
use embedder_traits::{
    AllowOrDeny, EmbedderMsg, MOST_NOTIFICATION_ACTIONS, NotificationEvent, NotificationId,
    NotificationInfo, NotificationTextDirection,
};
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, NullValue, UndefinedValue};
use js::rust::{HandleObject, HandleValue, MutableHandleValue};
use net_traits::image_cache::{
    ImageCache, ImageCacheResponseMessage, ImageCacheResult, ImageLoadListener,
    ImageOrMetadataAvailable, ImageResponse, PendingImageId,
};
use net_traits::request::{Destination, RequestBuilder, RequestId};
use net_traits::{FetchMetadata, FetchResponseMsg, NetworkError, ResourceFetchTiming};
use parking_lot::Mutex;
use pixels::RasterImage;
use rustc_hash::FxHashSet;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_base::generic_channel::{GenericCallback, SendError};
use servo_base::id::ServiceWorkerRegistrationId;
use servo_constellation_traits::StructuredSerializedData;
use servo_constellation_traits::service_workers::{PersistentNotification, ServiceWorkerMessage};
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;

use crate::dom::bindings::callback::{ExceptionHandling, RootedCallback};
use crate::dom::bindings::codegen::Bindings::NotificationBinding::{
    NotificationAction, NotificationDirection, NotificationMethods, NotificationOptions,
    NotificationPermission, NotificationPermissionCallback,
};
use crate::dom::bindings::codegen::Bindings::PermissionStatusBinding::{
    PermissionName, PermissionState,
};
use crate::dom::bindings::codegen::UnionTypes::UnsignedLongOrUnsignedLongSequence;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{AsHandleValue, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::bindings::utils::{to_frozen_array, to_frozen_object};
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::eventtarget::EventTarget;
use crate::dom::exchange::EmptyAnswer;
use crate::dom::globalscope::GlobalScope;
use crate::dom::performanceresourcetiming::InitiatorType;
use crate::dom::permissions::{
    AsyncPermissionRequest, descriptor_permission_state, record_permission_request_result,
    request_permission_to_use_async,
};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::fetch::fetch::{RequestWithGlobalScope, create_a_potential_cors_request_with_claim};
use crate::fetch::network_listener::{self, FetchResponseListener, ResourceTimingListener};
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

/// <https://notifications.spec.whatwg.org/#notifications>
///
/// Changed for Sanderling: shows, replaces and closes notifications, hears what the user does with
/// them, and can belong to a service worker.
#[dom_struct]
pub(crate) struct Notification {
    eventtarget: EventTarget,
    #[no_trace]
    info: NotificationInfo,
    /// <https://notifications.spec.whatwg.org/#data>
    #[ignore_malloc_size_of = "mozjs"]
    data: Heap<JSVal>,
    /// <https://notifications.spec.whatwg.org/#concept-origin>
    #[no_trace] // ImmutableOrigin is not traceable
    origin: ImmutableOrigin,
    /// Whether it belongs to a service worker. Nothing is ever fired at it then.
    ///
    /// <https://notifications.spec.whatwg.org/#persistent-notification>
    is_persistent: bool,
    is_closed: Cell<bool>,
    /// What is sent once the pictures have come, for one of a service worker.
    wish: DomRefCell<Option<PersistentWish>>,
    /// The pictures that are not there yet.
    #[no_trace] // RequestId is not traceable
    pending_request_ids: DomRefCell<FxHashSet<RequestId>>,
    /// <https://notifications.spec.whatwg.org/#image-resource>
    #[conditional_malloc_size_of]
    #[no_trace]
    image_resource: DomRefCell<Option<Arc<RasterImage>>>,
    /// <https://notifications.spec.whatwg.org/#icon-resource>
    #[conditional_malloc_size_of]
    #[no_trace]
    icon_resource: DomRefCell<Option<Arc<RasterImage>>>,
}

/// Somebody has called `showNotification()`.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct PersistentWish {
    promise: TracedPromise,
    #[no_trace]
    registration: ServiceWorkerRegistrationId,
    #[no_trace]
    data: StructuredSerializedData,
}

impl Notification {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        info: NotificationInfo,
        is_persistent: bool,
        data: HandleValue,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        let notification = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                eventtarget: EventTarget::new_inherited(),
                info,
                data: Heap::default(),
                origin: global.origin().immutable().clone(),
                is_persistent,
                is_closed: Cell::new(false),
                wish: DomRefCell::new(None),
                pending_request_ids: Default::default(),
                image_resource: DomRefCell::new(None),
                icon_resource: DomRefCell::new(None),
            }),
            global,
            proto,
        );
        notification.data.set(data.get());
        notification
    }

    /// One that the browser has, for `getNotifications()` and events.
    pub(crate) fn of_service_worker(
        cx: &mut JSContext,
        global: &GlobalScope,
        notification: PersistentNotification,
    ) -> DomRoot<Self> {
        rooted!(&in(cx) let mut data = UndefinedValue());
        if structuredclone::read_for_event(cx, global, notification.data, data.handle_mut()).is_none() {
            data.set(NullValue());
        }
        Self::new(cx, global, notification.info, true, data.handle(), None)
    }

    /// <https://notifications.spec.whatwg.org/#dom-serviceworkerregistration-shownotification>, from
    /// step 4 on. The promise gets the answer of the browser.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn show_for_service_worker(
        cx: &mut JSContext,
        global: &GlobalScope,
        registration: ServiceWorkerRegistrationId,
        title: DOMString,
        options: &NotificationOptions,
    ) -> RootedPromise {
        let promise = Promise::new(cx, global);
        let (info, data) = match create_notification(cx, global, title, options) {
            Ok(created) => created,
            Err(error) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        rooted!(&in(cx) let nothing = NullValue());
        let notification = Self::new(cx, global, info, true, nothing.handle(), None);
        *notification.wish.borrow_mut() = Some(PersistentWish {
            promise: promise.to_traced(),
            registration,
            data,
        });
        notification.fetch_resources_and_show_when_ready(cx);
        promise
    }

    /// <https://notifications.spec.whatwg.org/#notification-show-steps>, from step 3 on. The browser
    /// does the rest: it has the list of notifications, and replaces those with the same tag.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn show(&self, cx: &mut JSContext) {
        let global = self.global();
        let picture = |resource: &DomRefCell<Option<Arc<RasterImage>>>| {
            resource.borrow().as_ref().map(|image| image.to_shared())
        };
        let icon = picture(&self.icon_resource);
        let image = picture(&self.image_resource);

        if self.is_persistent {
            let Some(wish) = self.wish.borrow_mut().take() else {
                return;
            };
            let promise = wish.promise.root(cx);
            let notification = PersistentNotification {
                info: self.info.clone(),
                data: wish.data,
            };
            global.ask_service_workers_for(cx, &promise, EmptyAnswer::Undefined, |number| {
                ServiceWorkerMessage::ShowNotification {
                    number,
                    registration: wish.registration,
                    notification: Box::new(notification),
                    icon,
                    image,
                }
            });
            return;
        }

        // `close()` was faster than the pictures.
        if self.is_closed.get() {
            return;
        }
        // This keeps the object until the notification is gone, so that the events get to it.
        let this = Trusted::new(self);
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let events = GenericCallback::new(move |event| {
            let Ok(event) = event else {
                return;
            };
            let this = this.clone();
            task_source.queue(task!(notification_event: move |cx| {
                this.root().handle_event(cx, event);
            }));
        });
        let (Ok(events), Some(webview_id)) = (events, global.webview_id()) else {
            self.upcast::<EventTarget>().fire_event(cx, atom!("error"));
            return;
        };
        let notification = embedder_traits::Notification {
            info: self.info.clone(),
            origin: self.origin.clone(),
            icon,
            image,
            events,
        };
        global.send_to_embedder(EmbedderMsg::ShowNotification(
            Some(webview_id),
            Box::new(notification),
        ));
    }

    /// Something has happened to this notification, which is one of a page.
    fn handle_event(&self, cx: &mut JSContext, event: NotificationEvent) {
        let target = self.upcast::<EventTarget>();
        match event {
            NotificationEvent::Shown => {
                target.fire_event(cx, atom!("show"));
            },
            NotificationEvent::Refused => {
                target.fire_event(cx, atom!("error"));
            },
            // <https://notifications.spec.whatwg.org/#activating-a-notification>
            NotificationEvent::Clicked(_) => {
                let is_wanted = target.fire_cancelable_event(cx, atom!("click"));
                let global = self.global();
                if is_wanted && let Some(webview_id) = global.webview_id() {
                    global.send_to_embedder(EmbedderMsg::FocusWebView(webview_id, false));
                }
            },
            // <https://notifications.spec.whatwg.org/#close-steps>
            NotificationEvent::Closed { .. } => {
                self.is_closed.set(true);
                target.fire_event(cx, atom!("close"));
            },
        }
    }
}

impl NotificationMethods<crate::DomTypeHolder> for Notification {
    /// <https://notifications.spec.whatwg.org/#constructors>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        title: DOMString,
        options: &NotificationOptions,
    ) -> Fallible<DomRoot<Notification>> {
        // step 1: Check global is a ServiceWorkerGlobalScope
        if global.is::<ServiceWorkerGlobalScope>() {
            return Err(Error::Type(
                c"Notification constructor cannot be used in service worker.".to_owned(),
            ));
        }

        // step 2: Check options.actions must be empty
        if !options.actions.is_empty() {
            return Err(Error::Type(
                c"Actions are only supported for persistent notifications.".to_owned(),
            ));
        }

        // step 3: Create a notification with a settings object
        let (info, data) = create_notification(cx, global, title, options)?;
        rooted!(&in(cx) let mut own_data = UndefinedValue());
        structuredclone::read(cx, global, data, own_data.handle_mut())?;
        let notification = Self::new(cx, global, info, false, own_data.handle(), proto);

        // step 5.1: If the result of getting the notifications permission state is not "granted",
        //           then queue a task to fire an event named error on this, and abort these steps.
        if get_notifications_permission_state(global) != NotificationPermission::Granted {
            global
                .task_manager()
                .dom_manipulation_task_source()
                .queue_simple_event(notification.upcast(), atom!("error"));
        } else {
            // step 5.2: Run the notification show steps for notification
            // <https://notifications.spec.whatwg.org/#notification-show-steps>
            // step 1: Run the fetch steps for notification.
            notification.fetch_resources_and_show_when_ready(cx);
        }

        Ok(notification)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-permission>
    fn GetPermission(global: &GlobalScope) -> Fallible<NotificationPermission> {
        Ok(get_notifications_permission_state(global))
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-requestpermission>
    fn RequestPermission(
        cx: &mut JSContext,
        global: &GlobalScope,
        permission_callback: Option<RootedCallback<NotificationPermissionCallback>>,
    ) -> RootedPromise {
        // Step 2: Let promise be a new promise in this’s relevant Realm.
        let promise = Promise::new(cx, global);

        let uuid = Uuid::new_v4().simple().to_string();
        if let Some(callback) = permission_callback {
            global.add_notification_permission_request_callback(uuid.clone(), callback);
        }

        // Step 3: Run these steps in parallel:
        // Step 3.1: Let permissionState be the result of requesting permission to use
        //           "notifications".
        // Step 3.2: Queue a global task on the DOM manipulation task source given global to run
        //           these steps:
        let trusted_promise = Mutex::new(Some(TrustedPromise::from(&promise)));
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let answer = move |permission: Option<Result<AllowOrDeny, _>>| {
            let Some(trusted_promise) = trusted_promise.lock().take() else {
                return;
            };
            let uuid = uuid.clone();
            task_source.queue(task!(request_permission: move |cx| {
                let promise = trusted_promise.root(cx);
                let global = promise.global();
                if let Some(Ok(answer)) = permission {
                    record_permission_request_result(
                        PermissionName::Notifications,
                        &global,
                        answer,
                    );
                }
                // The user can also have closed the question without an answer.
                let permission = get_notifications_permission_state(&global);

                // Step 3.2.1: If deprecatedCallback is given,
                //             then invoke deprecatedCallback with « permissionState » and "report".
                if let Some(callback) = global
                    .remove_notification_permission_request_callback(uuid)
                    .as_deref()
                {
                    let _ = callback.Call__(cx, permission, ExceptionHandling::Report);
                }

                // Step 3.2.2: Resolve promise with permissionState.
                promise.resolve_native(cx, &permission);
            }));
        };
        let answer = Arc::new(Mutex::new(answer));
        let later = answer.clone();
        let callback = GenericCallback::new(move |result: Result<AllowOrDeny, SendError>| {
            later.lock()(Some(result))
        });
        match callback {
            Ok(callback)
                if matches!(
                    request_permission_to_use_async(
                        PermissionName::Notifications,
                        global,
                        callback.clone()
                    ),
                    AsyncPermissionRequest::Prompting
                ) => {},
            _ => answer.lock()(None),
        }

        promise
    }

    // <https://notifications.spec.whatwg.org/#dom-notification-onclick>
    event_handler!(click, GetOnclick, SetOnclick);
    // <https://notifications.spec.whatwg.org/#dom-notification-onshow>
    event_handler!(show, GetOnshow, SetOnshow);
    // <https://notifications.spec.whatwg.org/#dom-notification-onerror>
    event_handler!(error, GetOnerror, SetOnerror);
    // <https://notifications.spec.whatwg.org/#dom-notification-onclose>
    event_handler!(close, GetOnclose, SetOnclose);

    /// <https://notifications.spec.whatwg.org/#maximum-number-of-actions>
    fn MaxActions(_global: &GlobalScope) -> u32 {
        MOST_NOTIFICATION_ACTIONS as u32
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-title>
    fn Title(&self) -> DOMString {
        DOMString::from(&*self.info.title)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-dir>
    fn Dir(&self) -> NotificationDirection {
        match self.info.direction {
            NotificationTextDirection::Auto => NotificationDirection::Auto,
            NotificationTextDirection::LeftToRight => NotificationDirection::Ltr,
            NotificationTextDirection::RightToLeft => NotificationDirection::Rtl,
        }
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-lang>
    fn Lang(&self) -> DOMString {
        DOMString::from(&*self.info.language)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-body>
    fn Body(&self) -> DOMString {
        DOMString::from(&*self.info.body)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-tag>
    fn Tag(&self) -> DOMString {
        DOMString::from(&*self.info.tag)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-image>
    fn Image(&self) -> USVString {
        // step 1: If there is no this’s notification’s image URL, then return the empty string.
        // step 2: Return this’s notification’s image URL, serialized.
        address(&self.info.image_url)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-icon>
    fn Icon(&self) -> USVString {
        // step 1: If there is no this’s notification’s icon URL, then return the empty string.
        // step 2: Return this’s notification’s icon URL, serialized.
        address(&self.info.icon_url)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-badge>
    fn Badge(&self) -> USVString {
        // step 1: If there is no this’s notification’s badge URL, then return the empty string.
        // step 2: Return this’s notification’s badge URL, serialized.
        address(&self.info.badge_url)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-renotify>
    fn Renotify(&self) -> bool {
        self.info.renotify
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-silent>
    fn GetSilent(&self) -> Option<bool> {
        self.info.silent
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-requireinteraction>
    fn RequireInteraction(&self) -> bool {
        self.info.require_interaction
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-data>
    fn Data(&self, mut retval: MutableHandleValue) {
        retval.set(self.data.get());
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-actions>
    fn Actions(&self, cx: &mut JSContext, retval: MutableHandleValue) {
        // step 1: Let frozenActions be an empty list of type NotificationAction.
        rooted!(&in(cx) let mut frozen_actions = vec![]);

        // step 2: For each entry of this’s notification’s actions
        for action in &self.info.actions {
            let action = NotificationAction {
                action: DOMString::from(&*action.name),
                title: DOMString::from(&*action.title),
                // If entry’s icon URL is non-null,
                // then set action["icon"] to entry’s icon URL, icon_url, serialized.
                icon: action.icon_url.as_ref().map(|_| address(&action.icon_url)),
            };
            rooted!(&in(cx) let mut value = UndefinedValue());
            // step 2.5: Call Object.freeze on action, to prevent accidental mutation by scripts.
            to_frozen_object(cx, &action, value.handle_mut());
            // step 2.6: Append action to frozenActions.
            frozen_actions.push(value.get());
        }

        // step 3: Return the result of create a frozen array from frozenActions.
        to_frozen_array(cx, frozen_actions.as_slice(), retval);
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-vibrate>
    fn Vibrate(&self, cx: &mut JSContext, retval: MutableHandleValue) {
        to_frozen_array(cx, self.info.vibration.as_slice(), retval);
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-timestamp>
    fn Timestamp(&self) -> u64 {
        self.info.timestamp
    }

    /// <https://notifications.spec.whatwg.org/#dom-notification-close>
    fn Close(&self) {
        if self.is_closed.replace(true) {
            return;
        }
        let global = self.global();
        let id = self.info.id;
        if self.is_persistent {
            global.send_to_service_workers(ServiceWorkerMessage::CloseNotification(id));
        } else if let Some(webview_id) = global.webview_id() {
            // The event comes when it is gone.
            global.send_to_embedder(EmbedderMsg::CloseNotification(Some(webview_id), id));
        }
    }
}

fn address(url: &Option<ServoUrl>) -> USVString {
    USVString(url.as_ref().map(ServoUrl::to_string).unwrap_or_default())
}

/// <https://notifications.spec.whatwg.org/#create-a-notification-with-a-settings-object> and
/// <https://notifications.spec.whatwg.org/#create-a-notification>
fn create_notification(
    cx: &mut JSContext,
    global: &GlobalScope,
    title: DOMString,
    options: &NotificationOptions,
) -> Fallible<(NotificationInfo, StructuredSerializedData)> {
    let base_url = global.api_base_url();
    // The number of milliseconds from the Unix epoch to settings’s current wall time.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    // If options["silent"] is true and options["vibrate"] exists, then throw a TypeError.
    if options.silent == Some(true) && options.vibrate.is_some() {
        return Err(Error::Type(
            c"Can't specify vibration patterns when setting notification to silent.".to_owned(),
        ));
    }
    // If options["renotify"] is true and options["tag"] is the empty string, then throw a TypeError.
    if options.renotify && options.tag.is_empty() {
        return Err(Error::Type(
            c"tag must be set to renotify as an existing notification.".to_owned(),
        ));
    }
    // Set notification’s data to StructuredSerializeForStorage(options["data"]).
    let data = structuredclone::write(cx, options.data.as_handle_value(), None)?;
    // An address that cannot be parsed counts as none.
    let parse = |url: &Option<USVString>| base_url.join(&url.as_ref()?.0).ok();
    // For each entry in options["actions"], up to the maximum number of actions supported
    // (skip any excess entries):
    let actions = options.actions.iter().take(MOST_NOTIFICATION_ACTIONS);
    let actions = actions.map(|action| embedder_traits::NotificationAction {
        name: action.action.to_string(),
        title: action.title.to_string(),
        icon_url: parse(&action.icon),
    });
    let info = NotificationInfo {
        id: NotificationId::new(),
        title: title.to_string(),
        body: options.body.to_string(),
        tag: options.tag.to_string(),
        language: options.lang.to_string(),
        direction: match options.dir {
            NotificationDirection::Auto => NotificationTextDirection::Auto,
            NotificationDirection::Ltr => NotificationTextDirection::LeftToRight,
            NotificationDirection::Rtl => NotificationTextDirection::RightToLeft,
        },
        require_interaction: options.requireInteraction,
        renotify: options.renotify,
        silent: options.silent,
        // If options["vibrate"] exists, then validate and normalize it and
        // set notification’s vibration pattern to the return value.
        vibration: (options.vibrate.as_ref())
            .map(validate_and_normalize_vibration_pattern)
            .unwrap_or_default(),
        timestamp: options.timestamp.unwrap_or(now),
        icon_url: parse(&options.icon),
        badge_url: parse(&options.badge),
        image_url: parse(&options.image),
        actions: actions.collect(),
    };
    Ok((info, data))
}

/// <https://w3c.github.io/vibration/#dfn-validate-and-normalize>
fn validate_and_normalize_vibration_pattern(
    pattern: &UnsignedLongOrUnsignedLongSequence,
) -> Vec<u32> {
    // Step 1: If pattern is a list, proceed to the next step. Otherwise run the following substeps:
    let mut pattern: Vec<u32> = match pattern {
        UnsignedLongOrUnsignedLongSequence::UnsignedLong(value) => {
            // Step 1.1: Let list be an initially empty list, and add pattern to list.
            // Step 1.2: Set pattern to list.
            vec![*value]
        },
        UnsignedLongOrUnsignedLongSequence::UnsignedLongSequence(values) => values.clone(),
    };

    // Step 2: Let max length have the value 10.
    // Step 3: If the length of pattern is greater than max length, truncate pattern,
    //         leaving only the first max length entries.
    pattern.truncate(10);

    // If the length of the pattern is even and not zero then the last entry in the pattern will
    // have no effect so an implementation can remove it from the pattern at this point.
    if pattern.len().is_multiple_of(2) && !pattern.is_empty() {
        pattern.pop();
    }

    // Step 4: Let max duration have the value 10000.
    // Step 5: For each entry in pattern whose value is greater than max duration,
    //         set the entry's value to max duration.
    pattern.iter_mut().for_each(|entry| {
        *entry = 10000.min(*entry);
    });

    // Step 6: Return pattern.
    pattern
}

/// <https://notifications.spec.whatwg.org/#get-the-notifications-permission-state>
fn get_notifications_permission_state(global: &GlobalScope) -> NotificationPermission {
    let permission_state = descriptor_permission_state(PermissionName::Notifications, Some(global));
    match permission_state {
        PermissionState::Granted => NotificationPermission::Granted,
        PermissionState::Denied => NotificationPermission::Denied,
        PermissionState::Prompt => NotificationPermission::Default,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ResourceType {
    Image,
    Icon,
}

struct ResourceFetchListener {
    /// The ID of the pending image cache for this request.
    pending_image_id: PendingImageId,
    /// A reference to the global image cache.
    image_cache: Arc<dyn ImageCache>,
    /// Request status that indicates whether this request failed, and the reason.
    status: Result<(), NetworkError>,
    /// Resource URL of this request.
    url: ServoUrl,
}

impl FetchResponseListener for ResourceFetchListener {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    fn process_response(
        &mut self,
        _: &mut js::context::JSContext,
        _: &GlobalScope,
        request_id: RequestId,
        metadata: Result<FetchMetadata, NetworkError>,
    ) {
        self.status = network_listener::check_response_status(
            metadata.as_ref().ok().map(FetchMetadata::metadata),
        );

        self.image_cache.notify_pending_response(
            self.pending_image_id,
            FetchResponseMsg::ProcessResponse(request_id, metadata),
        );
    }

    fn process_response_chunk(
        &mut self,
        _: &mut js::context::JSContext,
        _: &GlobalScope,
        request_id: RequestId,
        payload: Bytes,
    ) {
        if self.status.is_ok() {
            self.image_cache.notify_pending_response(
                self.pending_image_id,
                FetchResponseMsg::ProcessResponseChunk(request_id, payload.into()),
            );
        }
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        self.image_cache.notify_pending_response(
            self.pending_image_id,
            FetchResponseMsg::ProcessResponseEOF(request_id, response.clone(), timing.clone()),
        );
        network_listener::submit_timing(cx, global, &self, &response, &timing);
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        _request_id: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }

    fn process_content_length(&mut self, request_id: RequestId, size: usize) {
        self.image_cache.notify_pending_response(
            self.pending_image_id,
            FetchResponseMsg::ProcessContentLength(request_id, size),
        );
    }
}

impl ResourceTimingListener for ResourceFetchListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (InitiatorType::Other, self.url.clone())
    }
}

impl Notification {
    fn build_resource_request(&self, url: &ServoUrl) -> RequestBuilder {
        let global = &self.global();
        let url = ensure_blob_referenced_by_url_is_kept_alive(global, url.clone());
        create_a_potential_cors_request_with_claim(
            global.webview_id(),
            url,
            Destination::Image,
            None, // TODO: check which CORS should be used
            None,
            global.get_referrer(),
        )
        .with_global_scope(global)
    }

    /// <https://notifications.spec.whatwg.org/#fetch-steps>
    ///
    /// The systems have no use for the badge and the icons of actions, so these stay where they are.
    fn fetch_resources_and_show_when_ready(&self, cx: &mut JSContext) {
        let wanted = [
            (&self.info.image_url, ResourceType::Image),
            (&self.info.icon_url, ResourceType::Icon),
        ];
        let requests: Vec<_> = wanted
            .into_iter()
            .filter_map(|(url, kind)| Some((self.build_resource_request(url.as_ref()?), kind)))
            .collect();
        if requests.is_empty() {
            return self.show(cx);
        }
        let ids = requests.iter().map(|(request, _)| request.id);
        self.pending_request_ids.borrow_mut().extend(ids);
        for (request, kind) in requests {
            self.fetch_and_show_when_ready(cx, request, kind);
        }
    }

    fn fetch_and_show_when_ready(
        &self,
        cx: &mut JSContext,
        request: RequestBuilder,
        resource_type: ResourceType,
    ) {
        let global: &GlobalScope = &self.global();
        let request_id = request.id;

        let cache_result = global.image_cache().get_cached_image_status(
            request.url.url(),
            global.origin().immutable(),
            None, // TODO: check which CORS should be used
        );
        match cache_result {
            ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                image, ..
            }) => {
                let image = image.as_raster_image();
                if image.is_none() {
                    warn!("Vector images are not supported in notifications yet");
                };
                self.set_resource_and_show_when_ready(cx, request_id, resource_type, image);
            },
            ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(
                _,
                pending_image_id,
            )) => {
                self.register_image_cache_callback(request_id, pending_image_id, resource_type);
            },
            ImageCacheResult::Pending(pending_image_id) => {
                self.register_image_cache_callback(request_id, pending_image_id, resource_type);
            },
            ImageCacheResult::ReadyForRequest(pending_image_id) => {
                self.register_image_cache_callback(request_id, pending_image_id, resource_type);
                self.fetch(pending_image_id, request, global);
            },
            ImageCacheResult::FailedToLoadOrDecode => {
                self.set_resource_and_show_when_ready(cx, request_id, resource_type, None);
            },
        };
    }

    fn register_image_cache_callback(
        &self,
        request_id: RequestId,
        pending_image_id: PendingImageId,
        resource_type: ResourceType,
    ) {
        let global: &GlobalScope = &self.global();
        let trusted_this = Trusted::new(self);
        let task_source = global.task_manager().networking_task_source().to_sendable();

        let callback = Box::new(move |response| {
            let trusted_this = trusted_this.clone();
            task_source.queue(task!(handle_response: move |cx| {
                let this = trusted_this.root();
                let ImageCacheResponseMessage::NotifyPendingImageLoadStatus(status) = response else {
                    warn!("Received unexpected message from image cache: {response:?}");
                    return;
                };
                this.handle_image_cache_response(cx, request_id, status.response, resource_type);
            }));
        });

        global.image_cache().add_listener(ImageLoadListener::new(
            callback,
            global.pipeline_id(),
            pending_image_id,
        ));
    }

    fn handle_image_cache_response(
        &self,
        cx: &mut JSContext,
        request_id: RequestId,
        response: ImageResponse,
        resource_type: ResourceType,
    ) {
        match response {
            ImageResponse::Loaded(image, _) => {
                let image = image.as_raster_image();
                if image.is_none() {
                    warn!("Vector images are not yet supported in notification attribute");
                };
                self.set_resource_and_show_when_ready(cx, request_id, resource_type, image);
            },
            ImageResponse::FailedToLoadOrDecode => {
                self.set_resource_and_show_when_ready(cx, request_id, resource_type, None);
            },
            _ => (),
        };
    }

    fn set_resource_and_show_when_ready(
        &self,
        cx: &mut JSContext,
        request_id: RequestId,
        resource_type: ResourceType,
        image: Option<Arc<RasterImage>>,
    ) {
        match resource_type {
            ResourceType::Image => {
                *self.image_resource.borrow_mut() = image;
            },
            ResourceType::Icon => {
                *self.icon_resource.borrow_mut() = image;
            },
        }

        // One can also come twice.
        let was_pending = self.pending_request_ids.borrow_mut().remove(&request_id);

        // <https://notifications.spec.whatwg.org/#notification-show-steps>
        // step 2: Wait for any fetches to complete and notification’s resources to be set
        if was_pending && self.pending_request_ids.borrow().is_empty() {
            self.show(cx);
        }
    }

    fn fetch(
        &self,
        pending_image_id: PendingImageId,
        request: RequestBuilder,
        global: &GlobalScope,
    ) {
        let context = ResourceFetchListener {
            pending_image_id,
            image_cache: global.image_cache(),
            url: request.url.url(),
            status: Ok(()),
        };

        global.fetch(
            request,
            context,
            global.task_manager().networking_task_source().into(),
        );
    }
}
