/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what pages, service workers and the constellation say to each other.
//!
//! The constellation, in the process of the browser, has the registrations and decides about their
//! states. It has the scripts loaded, starts the workers and hands them their events. A page or a
//! worker asks for something with a number of its own choice, and gets the answer with it as
//! [`ServiceWorkerEvent::Answer`].
//!
//! <https://w3c.github.io/ServiceWorker/>

use std::sync::Arc;

use embedder_traits::{NotificationId, NotificationInfo, PushAct, PushSubscriptionInfo};
use malloc_size_of_derive::MallocSizeOf;
use net_traits::cookie_context::{FramePlace, PassedOn};
use net_traits::policy_container::PolicyContainer;
use net_traits::service_workers::{WireBytes, WireRequest, WireResponse};
use pixels::SharedRasterImage;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericReceiver, GenericSender};
use servo_base::id::{PipelineId, ServiceWorkerId, ServiceWorkerRegistrationId, WebViewId};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::structured_data::StructuredSerializedData;

/// Chosen by who asks.
pub type ServiceWorkerNumber = u64;

/// <https://w3c.github.io/ServiceWorker/#dfn-state>
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum ServiceWorkerState {
    /// Scripts see this as `Installing`.
    Parsed,
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

/// <https://html.spec.whatwg.org/multipage/#workertype>
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum ServiceWorkerType {
    Classic,
    Module,
}

/// <https://w3c.github.io/ServiceWorker/#enumdef-serviceworkerupdateviacache>
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum UpdateViaCache {
    Imports,
    All,
    None,
}

/// What scripts see of a worker.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct ServiceWorkerInfo {
    pub id: ServiceWorkerId,
    pub script_url: ServoUrl,
    pub state: ServiceWorkerState,
}

/// What scripts see of a registration.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct ServiceWorkerRegistrationInfo {
    pub id: ServiceWorkerRegistrationId,
    pub scope: ServoUrl,
    pub update_via_cache: UpdateViaCache,
    pub installing: Option<ServiceWorkerInfo>,
    pub waiting: Option<ServiceWorkerInfo>,
    pub active: Option<ServiceWorkerInfo>,
}

/// <https://w3c.github.io/ServiceWorker/#enumdef-frametype>
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum ServiceWorkerFrameType {
    Auxiliary,
    TopLevel,
    Nested,
    None,
}

/// <https://w3c.github.io/ServiceWorker/#enumdef-clienttype>
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum ServiceWorkerClientType {
    Window,
    Worker,
    SharedWorker,
    All,
}

/// What a worker sees of a page.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct ServiceWorkerClientInfo {
    /// Random, so that it says nothing about other pages.
    pub id: String,
    pub url: ServoUrl,
    pub frame_type: ServiceWorkerFrameType,
    /// Never `All`.
    pub kind: ServiceWorkerClientType,
    pub is_visible: bool,
    pub is_focused: bool,
}

/// Why something was refused, as the kind of exception that scripts get.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub enum ServiceWorkerError {
    Type(String),
    Security(String),
    InvalidState(String),
    NotAllowed(String),
    InvalidAccess(String),
    Abort(String),
}

/// Goes with the origin and the place of the page or worker that sends it. The gateway checks
/// both. The pipeline that it comes from is that of the page, or that of the service worker, which
/// has one of its own.
#[derive(Debug, Deserialize, Serialize)]
pub enum ServiceWorkerMessage {
    /// A page wants to use `navigator.serviceWorker`. Everything about service workers comes to the
    /// callback from now on. The answer is the worker that controls the page. Only pages send this;
    /// a service worker gets the same as [`ToServiceWorker::Event`].
    Connect(
        GenericCallback<ServiceWorkerEvent>,
        GenericSender<Option<ServiceWorkerInfo>>,
    ),
    /// `register()`. Answer: `Registration`.
    Register {
        number: ServiceWorkerNumber,
        script_url: ServoUrl,
        scope: ServoUrl,
        kind: ServiceWorkerType,
        update_via_cache: UpdateViaCache,
    },
    /// `ready`. Answer: `Registration`, as soon as there is one with an active worker.
    WaitUntilReady(ServiceWorkerNumber),
    /// `getRegistration()`. Answer: `Registration` or `Nothing`.
    Find(ServiceWorkerNumber, ServoUrl),
    /// `getRegistrations()`. Answer: `Registrations`.
    List(ServiceWorkerNumber),
    /// `update()`. Answer: `Registration`.
    Update(ServiceWorkerNumber, ServiceWorkerRegistrationId),
    /// `unregister()`. Answer: `Done`, with whether there was one.
    Unregister(ServiceWorkerNumber, ServiceWorkerRegistrationId),
    /// `ServiceWorker.postMessage()`.
    PostToWorker(ServiceWorkerId, Box<StructuredSerializedData>),
    /// Changes what is `Some`. Answer: `Done`, or `InvalidState` if there is no active worker.
    SetPreload {
        number: ServiceWorkerNumber,
        registration: ServiceWorkerRegistrationId,
        is_enabled: Option<bool>,
        header: Option<Vec<u8>>,
    },
    /// Answer: `Preload`.
    GetPreload(ServiceWorkerNumber, ServiceWorkerRegistrationId),
    /// `showNotification()`. Answer: `Done`, or `Type` if the user does not allow it.
    ShowNotification {
        number: ServiceWorkerNumber,
        registration: ServiceWorkerRegistrationId,
        notification: Box<PersistentNotification>,
        icon: Option<Arc<SharedRasterImage>>,
        image: Option<Arc<SharedRasterImage>>,
    },
    /// `getNotifications()`, with a tag unless it is empty. Answer: `Notifications`.
    GetNotifications(ServiceWorkerNumber, ServiceWorkerRegistrationId, String),
    /// `Notification.close()`.
    CloseNotification(NotificationId),
    /// `PushManager` and `PushSubscription`. Answer: `Push`, or `Done` to `Unsubscribe`, with whether
    /// there was a subscription.
    Push(ServiceWorkerNumber, ServiceWorkerRegistrationId, PushAct),
    /// Only a service worker sends this.
    FromWorker(FromServiceWorker),
}

/// What only a service worker says. `number` is either that of the event, which the constellation
/// has chosen, or the worker's own for a question.
#[derive(Debug, Deserialize, Serialize)]
pub enum FromServiceWorker {
    /// The script has run for the first time. This comes before anything that the worker says about
    /// events. `is_fine` is false if it could not be loaded, parsed or run without an exception.
    Started {
        is_fine: bool,
        /// Whether there is a listener for `fetch` events. If not, no requests come.
        handles_fetch: bool,
    },
    /// An event is over, with everything that `waitUntil` was given. False if one of these promises
    /// was rejected. For `fetch` events too, after the answer.
    EventDone(ServiceWorkerNumber, bool),
    /// What `respondWith` got, or that it wasn't called.
    FetchAnswer(ServiceWorkerNumber, Box<FetchAnswer>),
    /// The next part of a body, for answers with `FetchBody::Streamed`.
    BodyPart(ServiceWorkerNumber, WireBytes),
    /// Nothing comes after this. False if reading failed.
    BodyEnd(ServiceWorkerNumber, bool),
    /// `skipWaiting()`. Answer: `Done`.
    SkipWaiting(ServiceWorkerNumber),
    /// `clients.claim()`. Answer: `Done`, or `InvalidState` if the worker isn't active.
    Claim(ServiceWorkerNumber),
    /// `clients.get()`. Answer: `Client` or `Nothing`.
    GetClient(ServiceWorkerNumber, String),
    /// `clients.matchAll()`. Answer: `Clients`, in the right order.
    MatchClients {
        number: ServiceWorkerNumber,
        include_uncontrolled: bool,
        kind: ServiceWorkerClientType,
    },
    /// `Client.postMessage()`.
    PostToClient(String, Box<StructuredSerializedData>),
    /// `WindowClient.focus()`. Answer: `Client`.
    Focus(ServiceWorkerNumber, String),
    /// `WindowClient.navigate()`. Answer: `Client` or `Nothing`.
    Navigate(ServiceWorkerNumber, String, ServoUrl),
    /// `clients.openWindow()`. Answer: `Client`, `Nothing`, or `InvalidAccess` if the user has not
    /// clicked on a notification.
    OpenWindow(ServiceWorkerNumber, ServoUrl),
    /// The worker's thread ends. It can also just be gone, with its process.
    Ended,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum FetchAnswer {
    /// `respondWith` was not called: the request goes to the network.
    NotHandled,
    /// `preventDefault` was called without an answer, or the answer was no good: the request fails.
    Failed,
    /// The body of the answer is `None` if `is_streamed`, and comes later. Otherwise it is all
    /// here.
    Response {
        response: WireResponse,
        is_streamed: bool,
    },
}

/// What a page or a worker hears. All of it is in the right order: a script that gets a registration
/// as an answer has the states that the events before it have told, for example.
#[derive(Debug, Deserialize, Serialize)]
pub enum ServiceWorkerEvent {
    Answer(ServiceWorkerNumber, Result<ServiceWorkerAnswer, ServiceWorkerError>),
    /// The workers of a registration are others now. Is for those that script has an object of.
    Changed(ServiceWorkerRegistrationInfo),
    /// Fires `updatefound` at the registration.
    UpdateFound(ServiceWorkerRegistrationId),
    /// Sets the state of a worker that script has an object of, and fires `statechange`.
    StateChanged(ServiceWorkerId, ServiceWorkerState),
    /// Another worker controls the page. Fires `controllerchange`.
    ControllerChanged(Option<ServiceWorkerInfo>),
    /// A worker has called `Client.postMessage()`. Fires `message` at `navigator.serviceWorker`.
    Message {
        source: ServiceWorkerInfo,
        origin: ImmutableOrigin,
        data: Box<StructuredSerializedData>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum ServiceWorkerAnswer {
    Nothing,
    Done(bool),
    Registration(ServiceWorkerRegistrationInfo),
    Registrations(Vec<ServiceWorkerRegistrationInfo>),
    Client(ServiceWorkerClientInfo),
    Clients(Vec<ServiceWorkerClientInfo>),
    Preload { is_enabled: bool, header: Vec<u8> },
    /// In the order in which they were shown.
    Notifications(Vec<PersistentNotification>),
    Push(Option<PushSubscriptionInfo>),
}

/// A notification that belongs to a registration. Its worker hears of clicks, also when no page is
/// open any longer.
///
/// <https://notifications.spec.whatwg.org/#persistent-notification>
#[derive(Debug, Deserialize, Serialize)]
pub struct PersistentNotification {
    pub info: NotificationInfo,
    /// Whatever the site wants to have with it.
    pub data: StructuredSerializedData,
}

impl Clone for PersistentNotification {
    fn clone(&self) -> Self {
        Self {
            info: self.info.clone(),
            // It never has anything that could only be in one place.
            data: self.data.clone_for_broadcast(),
        }
    }
}

/// What the user has done with a notification.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum NotificationAct {
    /// With the name of the action, which is empty if it was the notification itself.
    Click(String),
    Close,
}

/// Who has sent a message to a worker.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum ServiceWorkerMessageSource {
    Client(ServiceWorkerClientInfo),
    Worker(ServiceWorkerInfo),
}

/// What a running worker hears. The channel closes when it has to stop at once.
#[derive(Debug, Deserialize, Serialize)]
pub enum ToServiceWorker {
    /// Fires `install`.
    Install(ServiceWorkerNumber),
    /// Fires `activate`.
    Activate(ServiceWorkerNumber),
    /// Fires `fetch`.
    Fetch(ServiceWorkerNumber, Box<FetchEventInfo>),
    /// The answer to the request that goes out at the same time as the event, if the event says
    /// that there is one. The page's process may read all of it. `None` if it failed.
    Preload(ServiceWorkerNumber, Option<Box<WireResponse>>),
    /// Nobody wants the answer to this any longer.
    FetchAborted(ServiceWorkerNumber),
    /// Fires `message`.
    Message {
        number: ServiceWorkerNumber,
        source: ServiceWorkerMessageSource,
        origin: ImmutableOrigin,
        data: Box<StructuredSerializedData>,
    },
    /// Fires `notificationclick` or `notificationclose`.
    Notification {
        number: ServiceWorkerNumber,
        notification: Box<PersistentNotification>,
        act: NotificationAct,
    },
    /// Fires `push`, with the message of the site's server, if there is one.
    Push(ServiceWorkerNumber, Option<Vec<u8>>),
    Event(ServiceWorkerEvent),
    SetOnline(bool),
    /// Whether the worker still listens. It says `EventDone` with this number at once.
    Ping(ServiceWorkerNumber),
    /// The worker has been idle. It ends after what it is doing.
    Stop,
}

/// <https://w3c.github.io/ServiceWorker/#fetchevent>
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FetchEventInfo {
    pub request: WireRequest,
    pub is_reload: bool,
    /// Empty if there is none, as are the others.
    pub client_id: String,
    pub resulting_client_id: String,
    pub replaces_client_id: String,
    /// Whether [`ToServiceWorker::Preload`] follows.
    pub has_preload: bool,
    /// See `Request::passed_on`.
    pub passed_on: Option<Box<PassedOn>>,
}

/// Tells the script thread of a process to start a worker, in a thread of its own.
///
/// The worker loads its script and everything that it imports like any other worker, with requests
/// that carry `pipeline`. The network code answers these with what was stored when the worker was
/// installed, and stores what it loads during the installation.
#[derive(Debug, Deserialize, Serialize)]
pub struct NewServiceWorker {
    /// Made for this run of the worker. All its requests and messages carry it. No page has it.
    pub pipeline: PipelineId,
    /// Only for messages that need one. The worker is not part of a tab.
    pub webview: WebViewId,
    pub worker: ServiceWorkerInfo,
    pub kind: ServiceWorkerType,
    pub registration: ServiceWorkerRegistrationInfo,
    pub origin: ImmutableOrigin,
    pub frame_place: FramePlace,
    /// Whether it sends Global Privacy Control.
    pub privacy_control: bool,
    /// From the headers of the script.
    pub policy_container: PolicyContainer,
    pub is_online: bool,
    pub receiver: GenericReceiver<ToServiceWorker>,
}
