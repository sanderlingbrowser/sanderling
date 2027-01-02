/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use embedder_traits::{
    InputEventOutcome, JSValue, JavaScriptEvaluationError, JavaScriptEvaluationId,
    MediaSessionEvent, NewWebViewDetails, PermissionFeature, TraversalId,
};
use servo_base::generic_channel::GenericSender;
use servo_base::id::{PipelineId, WebViewId};
use servo_constellation_traits::NavigationRequestId;
use servo_url::{ImmutableOrigin, ServoUrl};
use servo_url::outside::OutsideLink;

/// Messages sent from the `Constellation` to the embedder.
pub enum ConstellationToEmbedderMsg {
    /// Informs the embedder that the constellation has completed shutdown.
    /// Required because the constellation can have pending calls to make
    /// (e.g. SetFrameTree) at the time that we send it an ExitMsg.
    ShutdownComplete,
    /// Sanderling: the question of a page that the embedder did not know of. `true` if the webview is
    /// about to show a page of this origin.
    SitePermission(
        WebViewId,
        ImmutableOrigin,
        PermissionFeature,
        GenericSender<Option<bool>>,
        bool,
    ),
    /// A history traversal operation completed.
    HistoryTraversalComplete(WebViewId, TraversalId),
    /// Notifies the embedder about media session events
    /// (i.e. when there is metadata for the active media session, playback state changes...).
    MediaSessionEvent(WebViewId, MediaSessionEvent),
    /// A pipeline panicked. First string is the reason, second one is the backtrace.
    Panic(WebViewId, String, Option<String>),
    /// Inform the embedding layer that a particular `InputEvent` was handled by Servo
    /// and the embedder can continue processing it, if necessary.
    InputEventsHandled(WebViewId, Vec<InputEventOutcome>),
    /// A `WebView` was destroyed.
    WebViewClosed(WebViewId),
    /// Inform the embedding layer that a JavaScript evaluation has
    /// finished with the given result.
    FinishJavaScriptEvaluation(
        JavaScriptEvaluationId,
        Result<JSValue, JavaScriptEvaluationError>,
    ),
    /// Whether or not to allow script to open a new tab/browser
    ///
    /// Sanderling: also says where it is to go, and whether the user has just used the page that
    /// asks. See `CreateNewWebViewRequest`.
    AllowOpeningWebView(
        WebViewId,
        Option<ServoUrl>,
        bool,
        GenericSender<Option<NewWebViewDetails>>,
    ),
    /// Sanderling: another page has taken the place of the one in this tab, or the same one was loaded
    /// again.
    PageChanged(WebViewId),
    /// Sanderling: whether this tab is on its way to another page that has not come yet.
    IsLeaving(WebViewId, bool),
    /// Whether or not to allow a pipeline to load a url.
    ///
    /// Sanderling: also has the number that the answer needs, and says whether it is the page of the
    /// whole tab, and not one in a frame.
    /// Sanderling: the last two are whether it is for the whole tab, and whether it is as if a plain
    /// link was clicked: no form that sends something, and not in the place of the page before.
    AllowNavigationRequest(WebViewId, PipelineId, NavigationRequestId, ServoUrl, bool, bool),
    /// Sanderling: a page wants to go to an address that is for another app. The page stays.
    OutsideLink(WebViewId, OutsideLink),
    /// The history state has changed. Sanderling: with the page that the current entry is of.
    HistoryChanged(WebViewId, PipelineId, Vec<ServoUrl>, usize),
    /// Added for Sanderling: pages that were left long ago are not kept any more.
    LeftPagesGone(WebViewId),
    /// A pipeline exited, whether cleanly or because its content process died.
    PipelineExited(PipelineId),
}
