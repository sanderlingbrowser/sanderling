/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::service_workers::{
    NotificationAct, PersistentNotification, ServiceWorkerNumber,
};
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::ExtendableEventMethods;
use crate::dom::bindings::codegen::Bindings::NotificationEventBinding::{
    NotificationEventInit, NotificationEventMethods,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::notification::Notification;
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

/// Added for Sanderling: the user has clicked on a notification of a service worker, or has put it
/// away.
///
/// <https://notifications.spec.whatwg.org/#notificationevent>
#[dom_struct]
pub(crate) struct NotificationEvent {
    event: ExtendableEvent,
    notification: Dom<Notification>,
    /// Empty if it was the notification itself.
    action: TracedDOMString,
}

impl NotificationEvent {
    #[expect(clippy::too_many_arguments)]
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
        notification: &Notification,
        action: DOMString,
    ) -> DomRoot<NotificationEvent> {
        let event = Box::new(NotificationEvent {
            event: ExtendableEvent::new_inherited(),
            notification: Dom::from_ref(notification),
            action: action.traced(),
        });
        let event = reflect_dom_object_with_proto(cx, event, worker, proto);
        event
            .upcast::<Event>()
            .init_event(type_, bubbles, cancelable);
        event
    }

    /// <https://notifications.spec.whatwg.org/#fire-a-service-worker-notification-event>
    pub(crate) fn dispatch(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        number: ServiceWorkerNumber,
        notification: PersistentNotification,
        act: NotificationAct,
    ) {
        let global = worker.upcast::<GlobalScope>();
        let notification = Notification::of_service_worker(cx, global, notification);
        let (type_, action) = match act {
            NotificationAct::Click(action) => ("notificationclick", action),
            NotificationAct::Close => ("notificationclose", String::new()),
        };
        let event = Self::new_with_proto(
            cx,
            worker,
            None,
            Atom::from(type_),
            false,
            false,
            &notification,
            action.into(),
        );
        let event = event.upcast::<ExtendableEvent>();
        event.fire(cx, worker, number);
        event.end_if_done();
    }
}

impl NotificationEventMethods<crate::DomTypeHolder> for NotificationEvent {
    /// <https://notifications.spec.whatwg.org/#dom-notificationevent-notificationevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &NotificationEventInit,
    ) -> Fallible<DomRoot<NotificationEvent>> {
        Ok(Self::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
            &init.notification,
            init.action.clone(),
        ))
    }

    /// <https://notifications.spec.whatwg.org/#dom-notificationevent-notification>
    fn Notification(&self) -> DomRoot<Notification> {
        DomRoot::from_ref(&*self.notification)
    }

    /// <https://notifications.spec.whatwg.org/#dom-notificationevent-action>
    fn Action(&self) -> DOMString {
        self.action.clone().root()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
