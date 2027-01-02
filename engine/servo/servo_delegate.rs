/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use embedder_traits::{ConsoleLogLevel, Notification, NotificationEvent, NotificationId, PermissionFeature, PushAct, PushAnswer};
use servo_base::generic_channel::{self, GenericCallback};
use servo_base::id::WebViewId;
use servo_url::ImmutableOrigin;
use url::Url;


use crate::webview_delegate::{AllowOrDenyRequest, WebResourceLoad};

#[derive(Debug)]
pub enum ServoError {
    /// The channel to the off-the-main-thread web engine has been lost. No further
    /// attempts to communicate will happen. This is an unrecoverable error in Servo.
    LostConnectionWithBackend,
    /// The devtools server, used to expose pages to remote web inspectors has failed
    /// to start.
    DevtoolsFailedToStart,
    /// Failed to send response to delegate request.
    ResponseFailedToSend(generic_channel::SendError),
}

pub trait ServoDelegate {
    /// Notification that Servo has received a major error.
    fn notify_error(&self, _error: ServoError) {}
    /// Report that the DevTools server has started on the given `port`. The `token` that
    /// be used to bypass the permission prompt from the DevTools client.
    fn notify_devtools_server_started(&self, _port: u16, _token: String) {}
    /// Request a DevTools connection from a DevTools client. Typically an embedder application
    /// will show a permissions prompt when this happens to confirm a connection is allowed.
    fn request_devtools_connection(&self, _request: AllowOrDenyRequest) {}
    /// Triggered when Servo will load a web (HTTP/HTTPS) resource. The load may be
    /// intercepted and alternate contents can be loaded by the client by calling
    /// [`WebResourceLoad::intercept`]. If not handled, the load will continue as normal.
    ///
    /// Note: This delegate method is called for all resource loads not associated with a
    /// [`WebView`](crate::WebView).  For loads associated with a [`WebView`](crate::WebView),
    /// Servo  will call [`crate::WebViewDelegate::load_web_resource`].
    fn load_web_resource(&self, _load: WebResourceLoad) {}

    /// Request to display a notification. Sanderling: this is one of a service worker. Has to answer
    /// with [`NotificationEvent::Shown`] or [`NotificationEvent::Refused`].
    fn show_notification(&self, notification: Notification) {
        let _ = notification.events.send(NotificationEvent::Refused);
    }

    /// Sanderling: a service worker or its site does not need this notification any longer.
    fn close_notification(&self, _notification: NotificationId) {}

    /// Sanderling: the user has clicked on a notification of this origin's service worker, which
    /// wants to open this address. The answer is the new tab. The request for the page has to look
    /// like one from that origin, see `WebViewBuilder::opened_by`.
    fn open_window_for_worker(
        &self,
        _url: Url,
        _origin: ImmutableOrigin,
        answer: GenericCallback<Option<WebViewId>>,
    ) {
        let _ = answer.send(None);
    }

    /// Sanderling: the site of the service worker registration with this scope wants something about
    /// push messages.
    fn push(&self, _scope: Url, _act: PushAct, answer: Option<GenericCallback<PushAnswer>>) {
        if let Some(answer) = answer {
            let _ = answer.send(PushAnswer::NotAllowed);
        }
    }

    /// Sanderling: whether a service worker of this origin may do something. `None` if the user has
    /// not decided.
    fn site_permission(
        &self,
        _origin: ImmutableOrigin,
        _feature: PermissionFeature,
    ) -> Option<bool> {
        Some(false)
    }

    /// A console message was logged by content not associated with a specific
    /// [`WebView`](crate::WebView).
    ///
    /// <https://developer.mozilla.org/en-US/docs/Web/API/Console_API>
    fn show_console_message(&self, _level: ConsoleLogLevel, _message: String) {}
}

pub(crate) struct DefaultServoDelegate;
impl ServoDelegate for DefaultServoDelegate {}
