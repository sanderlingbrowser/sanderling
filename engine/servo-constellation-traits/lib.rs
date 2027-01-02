/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The interface to the `Constellation`, which prevents other crates from depending directly on
//! the `constellation` crate itself. In addition to all messages to the `Constellation`, this
//! crate is responsible for defining types that cross the process boundary from the
//! embedding/rendering layer all the way to script, thus it should have very minimal dependencies
//! on other parts of Servo.

mod from_script_message;
mod structured_data;
pub mod navigation_entries;
pub mod service_workers;
pub mod web_locks;

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use accesskit::ActionRequest;
use embedder_traits::user_contents::{
    UserContentManagerId, UserScript, UserScriptId, UserStyleSheet, UserStyleSheetId,
};
use embedder_traits::{
    EmbedderControlId, EmbedderControlResponse, InputEventAndId, JavaScriptEvaluationId,
    MediaSessionActionType, NewWebViewDetails, PaintHitTestResult, PermissionFeature, Theme, TraversalId, UrlRequest,
    ViewportDetails, WebDriverCommandMsg,
};
pub use from_script_message::*;
use keyboard_types::Modifiers;
use malloc_size_of_derive::MallocSizeOf;
use paint_api::PinchZoomInfos;
use paint_api::display_list::{PaintTimingInfo, ScrollPosition};
use profile_traits::mem::MemoryReportResult;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::GenericCallback;
use servo_base::id::{
    ContainerTimingID, LCPCandidateID, MessagePortId, PipelineId, ScriptEventLoopId, WebViewId,
};
use servo_canvas_traits::webgl::GenericSender;
use servo_config::prefs::PrefValue;
use servo_url::{ImmutableOrigin, ServoUrl};
pub use structured_data::*;
use strum::IntoStaticStr;
use webrender_api::units::LayoutVector2D;
use webrender_api::{ExternalScrollId, ImageKey};

/// Added for Sanderling: the number of a request of a page to go elsewhere. Only the constellation
/// gives them out, and none twice.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NavigationRequestId(pub u64);

/// Added for Sanderling: a process that the browser has started, for saying what takes memory. All of
/// this is what the browser knows, and nothing that the process says about itself.
#[derive(Clone, Debug)]
pub struct ProcessUse {
    /// The number that the system has given it.
    pub id: u32,
    pub owner: ProcessOwner,
    /// The tabs that it has pages in, also those that were left and can be gone back to.
    pub pages: Vec<(WebViewId, PageRole)>,
}

/// Added for Sanderling: whose pages a process has.
#[derive(Clone, Debug, PartialEq)]
pub enum ProcessOwner {
    /// A site, such as `example.com`.
    Site(String),
    /// The extension with this id.
    Extension(String),
    /// Files of this computer.
    Files,
    /// The browser itself: its own pages, what all pages share, or a process that waits for a site.
    Browser,
    /// Pages without a site, such as those of `data:` addresses.
    Nobody,
}

/// Added for Sanderling: what a page is in its tab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageRole {
    /// What the tab shows.
    Top,
    Frame,
    /// The user has left it, and can go back.
    Left,
    /// The empty page of a tab that sleeps.
    Asleep,
}

/// Messages to the Constellation from the embedding layer, whether from `ServoRenderer` or
/// from `libservo` itself.
#[derive(IntoStaticStr)]
pub enum EmbedderToConstellationMessage {
    /// Exit the constellation.
    Exit,
    /// Whether to allow script to navigate.
    ///
    /// Sanderling: also says which request of the page this answers.
    AllowNavigationResponse(PipelineId, NavigationRequestId, bool),
    /// Request to load a page, with optionally additional data in [`URLRequest`].
    LoadUrl(WebViewId, UrlRequest),
    /// Request to traverse the joint session history of the provided browsing context.
    TraverseHistory(SessionHistoryTraversalRequest),
    /// Inform the Constellation that a `WebView`'s [`ViewportDetails`] have changed.
    ChangeViewportDetails(WebViewId, ViewportDetails, WindowSizeType),
    /// Inform the constellation of a theme change.
    ThemeChange(WebViewId, Theme),
    /// Sanderling: a page asks what it may do, and is not the one that the browser knows of in this
    /// webview. Comes back as `ConstellationToEmbedderMsg::SitePermission`, after the news of the
    /// page if there is a new one.
    SitePermission(WebViewId, ImmutableOrigin, PermissionFeature, GenericSender<Option<bool>>),
    /// Sanderling: this page has to say again what it looks like, as the painter has lost it.
    PaintAgain(WebViewId),
    /// Requests that the constellation instruct script/layout to try to layout again and tick
    /// animations.
    TickAnimation(Vec<WebViewId>),
    /// Notify the `ScriptThread` that the Servo renderer is no longer waiting on
    /// asynchronous image uploads for the given `Pipeline`. These are mainly used
    /// by canvas to perform uploads while the display list is being built.
    NoLongerWaitingOnAsynchronousImageUpdates(Vec<PipelineId>),
    /// Dispatch a webdriver command
    WebDriverCommand(WebDriverCommandMsg),
    /// Reload a top-level browsing context.
    Reload(WebViewId),
    /// Added for Sanderling: the user does not want to wait for a page any more.
    StopLoading(WebViewId),
    /// A log entry, with the top-level browsing context id and thread name
    LogEntry(Option<ScriptEventLoopId>, Option<String>, LogEntry),
    /// Create a new top level browsing context.
    ///
    /// Sanderling: also has the origin that opens it, if it is not the user. That decides about
    /// cookies.
    NewWebView(ServoUrl, Option<ImmutableOrigin>, NewWebViewDetails),
    /// Close a top level browsing context.
    CloseWebView(WebViewId),
    /// Added for Sanderling: how long pages that were left stay in memory for going back.
    KeepLeftPagesFor(Duration),
    /// Set whether a WebView has system focus. This corresponds to the [HTML
    /// specification's] concept of "system focus" and is distinct from the browsing
    /// context or element that has focus within the WebView.
    SetWebViewHasSystemFocus(WebViewId, bool),
    /// Added for Sanderling: the page that was loaded before anybody had opened it is opened.
    OpenPrepared(WebViewId),
    /// Added for Sanderling: the page is left for one in another webview, and only kept for going
    /// back. Or it is not any more. `LeftPagesGone` tells when it can't be kept.
    SetWebViewLeft(WebViewId, bool),
    /// Forward an input event to an appropriate ScriptTask.
    ForwardInputEvent(WebViewId, InputEventAndId, Option<PaintHitTestResult>),
    /// Added for Sanderling: which of Alt, Ctrl, Shift and the Windows key are down. Key events do not
    /// tell when one comes up in another window.
    SetHeldModifiers(Modifiers),
    /// Request that the given pipeline refresh the cursor by doing a hit test at the most
    /// recently hovered cursor position and resetting the cursor. This happens after a
    /// display list update is rendered.
    RefreshCursor(PipelineId),
    /// Request to exit from fullscreen mode
    ExitFullScreen(WebViewId),
    /// Media session action.
    MediaSessionAction(MediaSessionActionType),
    /// Notify the Constellation that a WebView has been hidden. Hidden `WebView`s are throttled,
    /// which means they use less resources, by stopping animations and running timers at a
    /// heavily limited rate.
    SetWebViewHidden(WebViewId, bool),
    /// The Servo renderer scrolled and is updating the scroll states of the nodes in the
    /// given pipeline via the constellation.
    SetScrollStates(PipelineId, ScrollStateUpdate),
    /// Notify the constellation that a particular paint metric event has happened for the given pipeline.
    PaintMetric(PipelineId, PaintMetricEvent),
    /// Evaluate a JavaScript string in the context of a `WebView`. When execution is complete or an
    /// error is encountered, a correpsonding message will be sent to the embedding layer.
    EvaluateJavaScript(WebViewId, JavaScriptEvaluationId, String),
    /// Create a memory report and return it via the [`GenericCallback`]
    CreateMemoryReport(GenericCallback<MemoryReportResult>),
    /// Added for Sanderling: says which processes there are.
    ListProcesses(std::sync::mpsc::Sender<Vec<ProcessUse>>),
    /// Sends the generated image key to the image cache associated with this pipeline.
    SendImageKeysForPipeline(PipelineId, Vec<ImageKey>),
    /// A set of preferences were updated with the given new values.
    PreferencesUpdated(Vec<(&'static str, PrefValue)>),
    /// Added for Sanderling: the user has chosen whether Global Privacy Control is sent.
    PrivacyControlTurned,
    /// Added for Sanderling: what the browser has said about the spelling of words counts no more.
    SpellingChanged,
    /// Request preparation for a screenshot of the given WebView. The Constellation will
    /// send a message to the Embedder when the screenshot is ready to be taken.
    RequestScreenshotReadiness(WebViewId),
    /// A response to a request to show an embedder user interface control.
    EmbedderControlResponse(EmbedderControlId, EmbedderControlResponse),
    /// An action to perform on the given `UserContentManagerId`.
    UserContentManagerAction(UserContentManagerId, UserContentManagerAction),
    /// Update pinch zoom details stored in the top level window
    UpdatePinchZoomInfos(PipelineId, PinchZoomInfos),
    /// Activate or deactivate accessibility features for the given `WebView`.
    SetAccessibilityActive(WebViewId, bool),
    /// Forward an incoming [`accesskit::ActionRequest`] to the correct pipeline.
    ForwardAccessibilityAction(ActionRequest),
    /// Clears the session history for the `WebView` with the given `WebViewId`, leaving
    /// the `WebView` with only the current URL in its session history.
    ClearSessionHistory(WebViewId),
    /// Inform the `Constellation` that the embedder has changed the network
    /// online state.
    SetNetworkOnlineState(bool),
    /// Stores the http cache to disk and sends a message back when it is done.
    StoreCacheToDisk(GenericSender<()>),
}

pub enum UserContentManagerAction {
    AddUserScript(UserScript),
    DestroyUserContentManager,
    RemoveUserScript(UserScriptId),
    AddUserStyleSheet(UserStyleSheet),
    RemoveUserStyleSheet(UserStyleSheetId),
}

/// A description of a paint metric that is sent from the Servo renderer to the
/// constellation and then forwarded to the script thread.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum PaintMetricEvent {
    FirstPaint(PaintTimingInfo, bool /* first_reflow */),
    FirstContentfulPaint(PaintTimingInfo, bool /* first_reflow */),
    LargestContentfulPaint(PaintTimingInfo, LCPCandidateID),
    /// The Container Timing updates presented in a single composited frame. Script holds
    /// the records these IDs refer to; all paint contributes is the frame's paint time.
    /// <https://wicg.github.io/container-timing/>
    ContainerTiming(CrossProcessInstant, Vec<ContainerTimingID>),
    /// Added for Sanderling: the old pictures of a view transition are painted.
    OldTransitionPictures,
}

impl fmt::Debug for EmbedderToConstellationMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let variant_string: &'static str = self.into();
        write!(formatter, "ConstellationMsg::{variant_string}")
    }
}

/// A log entry reported to the constellation
/// We don't report all log entries, just serious ones.
/// We need a separate type for this because `LogLevel` isn't serializable.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum LogEntry {
    /// Panic, with a reason and backtrace
    Panic(String, String),
    /// Error, with a reason
    Error(String),
    /// warning, with a reason
    Warn(String),
}

/// The type of window size change.
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum WindowSizeType {
    /// Initial load.
    Initial,
    /// Window resize.
    Resize,
}

/// The direction of a history traversal
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum TraversalDirection {
    /// Travel forward the given number of documents.
    Forward(usize),
    /// Travel backward the given number of documents.
    Back(usize),
}

/// The source of a [`HistoryTraversalRequest`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum HistoryTraversalSource {
    /// The traversal was triggered from the embedder, which means it is expecting
    /// a notification when the request has completed.
    Embedder,
    /// The traversal was triggered from the script event loop.
    Script,
}

/// A history traversal request.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionHistoryTraversalRequest {
    /// An identifier that uniquely identifies this [`HistoryTraversalRequest`].
    pub id: TraversalId,
    /// The `WebView` that should be traversed.
    pub webview_id: WebViewId,
    /// The direction and number of steps that should be traversed.
    pub direction: TraversalDirection,
    /// The [`HistoryTraversalSource`] of this [`HistoryTraversalRequest`].
    pub source: HistoryTraversalSource,
}

impl SessionHistoryTraversalRequest {
    /// Create a new [`HistoryTraversalRequest`] either due to an embedder API call
    /// or a script-initiated history traversal.
    pub fn new(
        webview_id: WebViewId,
        direction: TraversalDirection,
        source: HistoryTraversalSource,
    ) -> Self {
        Self {
            id: TraversalId::new(),
            webview_id,
            direction,
            source,
        }
    }
}

/// A task on the <https://html.spec.whatwg.org/multipage/#port-message-queue>
#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct PortMessageTask {
    /// The origin of this task.
    pub origin: ImmutableOrigin,
    /// A data-holder for serialized data and transferred objects.
    pub data: StructuredSerializedData,
}

/// The information needed by a global to process the transfer of a port.
#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct PortTransferInfo {
    /// <https://html.spec.whatwg.org/multipage/#port-message-queue>
    pub port_message_queue: VecDeque<PortMessageTask>,
    /// A boolean indicating whether the port has been disentangled while in transfer,
    /// if so, the disentanglement should be completed along with the transfer.
    /// <https://html.spec.whatwg.org/multipage/#disentangle>
    pub disentangled: bool,
}

/// Messages for communication between the constellation and a global managing ports.
#[derive(Debug, Deserialize, Serialize)]
#[expect(clippy::large_enum_variant)]
pub enum MessagePortMsg {
    /// Complete the transfer for a batch of ports.
    CompleteTransfer(FxHashMap<MessagePortId, PortTransferInfo>),
    /// Complete the transfer of a single port,
    /// whose transfer was pending because it had been requested
    /// while a previous failed transfer was being rolled-back.
    CompletePendingTransfer(MessagePortId, PortTransferInfo),
    /// <https://html.spec.whatwg.org/multipage/#disentangle>
    CompleteDisentanglement(MessagePortId),
    /// Handle a new port-message-task.
    NewTask(MessagePortId, PortMessageTask),
}

/// A data structure which contains information for the pipeline after a scroll happens in the
/// embedder-side `WebView`.
#[derive(Debug, Deserialize, Serialize)]
pub struct ScrollStateUpdate {
    /// The [`ExternalScrollId`] of the node that that was scrolled.
    pub scrolled_node: ExternalScrollId,
    /// A map containing the scroll offsets of the entire scroll tree. This is necessary,
    /// because scroll events can cause other nodes to scroll due to sticky positioning.
    pub offsets: FxHashMap<ExternalScrollId, ScrollPosition>,
}
