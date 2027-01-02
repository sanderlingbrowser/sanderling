/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;
use std::time::Instant;

use embedder_traits::frame_features::FrameFeature;
use embedder_traits::{AnimationState, FocusSequenceNumber};
use layout_api::ScriptThreadFactory;
use log::{debug, error, warn};
use net_traits::cookie_context::FramePlace;
use paint_api::{CompositionPipeline, PaintMessage, PaintProxy};
use rustc_hash::FxHashSet;
use script_traits::{
    DiscardBrowsingContext, DocumentActivity, NewPipelineInfo, ScriptThreadMessage,
};
use servo_base::generic_channel::SendError;
use servo_base::id::{BrowsingContextId, HistoryStateId, PipelineId, WebViewId, WorkerId};
use servo_constellation_traits::{LoadData, TargetSnapshotParams};
use servo_url::{ImmutableOrigin, MutableOrigin, OriginSnapshot, ServoUrl};

use crate::Constellation;
use crate::constellation::BrowsingContextGroupRef;
use crate::event_loop::EventLoop;

/// A `Pipeline` is the constellation's view of a `Window`. Each pipeline has an event loop
/// (executed by a script thread). A script thread may be responsible for many pipelines.
pub struct Pipeline {
    /// The ID of the pipeline.
    pub id: PipelineId,

    /// The ID of the browsing context that contains this Pipeline.
    pub browsing_context_id: BrowsingContextId,

    /// The [`WebViewId`] of the `WebView` that contains this Pipeline.
    pub webview_id: WebViewId,

    pub opener: Option<BrowsingContextId>,

    /// The event loop handling this pipeline.
    pub event_loop: Rc<EventLoop>,

    /// Sanderling: the group of the windows that its scripts may know of.
    pub(crate) group: BrowsingContextGroupRef,

    /// A channel to `Paint`.
    pub paint_proxy: PaintProxy,

    /// The most recently loaded URL in this pipeline.
    /// Note that this URL can change, for example if the page navigates
    /// to a hash URL.
    pub url: ServoUrl,

    /// Whether this pipeline is currently running animations. Pipelines that are running
    /// animations cause composites to be continually scheduled.
    pub animation_state: AnimationState,

    /// Whether the document for this pipeline has active animation frame callbacks.
    pub document_callbacks_active: bool,

    /// Workers in this pipeline with active animation frame callbacks.
    pub worker_callbacks_active: FxHashSet<WorkerId>,

    /// The last aggregate animation-callback state sent to Paint.
    pub last_callbacks_active_sent_to_paint: bool,

    /// The child browsing contexts of this pipeline (these are iframes in the document).
    pub children: Vec<BrowsingContextId>,

    /// The Load Data used to create this pipeline.
    pub load_data: LoadData,

    /// Sanderling: what else this pipeline was created with, for loading it again when its address
    /// leads to another site.
    pub(crate) target_snapshot_params: TargetSnapshotParams,
    pub(crate) frame_name: Option<String>,

    /// The active history state for this pipeline.
    pub history_state_id: Option<HistoryStateId>,

    /// Has this pipeline received a notification that it is completely loaded?
    pub completely_loaded: bool,

    /// Has this pipeline reported the end of its load? (No matter aborted or not)
    pub load_finished: bool,

    /// The title of this pipeline's document.
    pub title: String,

    /// The [`FocusSequenceNumber`] of this [`Pipeline`].
    pub focus_sequence: FocusSequenceNumber,

    /// Whether or not this [`Pipeline`] has an actively loading/loaded document. When there is
    /// no active document, the [`Pipeline`] will never be unthrottled. Throttled pipelines do
    /// not update animations and their timers are slowed.
    has_active_document: bool,

    /// Added for Sanderling: since when it has had none.
    pub(crate) left_at: Option<Instant>,

    /// Sanderling: it was asked to end, and has not said yet that it has.
    pub(crate) is_closing: bool,

    /// Added for Sanderling: whether the user has typed or chosen something in it.
    pub(crate) is_edited: bool,

    /// Added for Sanderling: whether the user has pressed a key or button in it or in one of its
    /// frames. Its process says so too, but one that has been taken over could lie.
    pub(crate) was_used: bool,

    /// Added for Sanderling: the origin of its page and those of the pages around it, as its process
    /// has told them. None until then.
    pub(crate) origin_details: Option<(OriginSnapshot, Vec<ImmutableOrigin>)>,
}

impl Pipeline {
    /// Added for Sanderling: where its page is, which decides about the cookies of pages in its
    /// frames.
    pub(crate) fn frame_place(&self) -> FramePlace {
        FramePlace::of_page(&self.load_data.page_origin(), self.load_data.parent_place.as_ref())
    }

    /// Added for Sanderling: see `origin_details`. A page that has not told them yet is still at the
    /// start of its load, so this is then what the browser knows itself.
    pub(crate) fn origin_details(&self) -> (OriginSnapshot, Vec<ImmutableOrigin>) {
        self.origin_details.clone().unwrap_or_else(|| {
            let origin = MutableOrigin::new(self.load_data.page_origin());
            let top = self.load_data.parent_place.iter().map(|place| place.top.clone());
            (origin.snapshot(), top.collect())
        })
    }

    /// Added for Sanderling: whether the pages around its page let it use this. What the header of its
    /// own page says about that, only its process knows.
    pub(crate) fn may_use(&self, feature: FrameFeature) -> bool {
        self.load_data.frame_features.as_ref().is_none_or(|features| {
            // The second one is after redirects within the site.
            features.allow(feature, &self.load_data.page_origin()) ||
                features.allow(feature, &self.url.origin())
        })
    }

    /// Possibly starts a script thread, in a new process if requested.
    pub(crate) fn spawn<STF: ScriptThreadFactory>(
        new_pipeline_info: NewPipelineInfo,
        event_loop: Rc<EventLoop>,
        group: BrowsingContextGroupRef,
        constellation: &Constellation<STF>,
        webview_hidden: bool,
    ) -> Result<Self, SendError> {
        event_loop.add_webview(new_pipeline_info.webview_state.id);
        event_loop.add_page(
            new_pipeline_info.new_pipeline_id,
            new_pipeline_info.webview_state.id,
            &new_pipeline_info.load_data,
        );
        let target_snapshot_params = new_pipeline_info.target_snapshot_params;
        let frame_name = new_pipeline_info.frame_name.clone();
        if let Err(error) = event_loop.send(ScriptThreadMessage::SpawnPipeline(
            new_pipeline_info.clone(),
        )) {
            error!("Could not spawn Pipeline in EventLoop: {error}");
            return Err(error);
        }

        let mut pipeline = Self::new_already_spawned(
            new_pipeline_info.new_pipeline_id,
            new_pipeline_info.browsing_context_id,
            new_pipeline_info.webview_state.id,
            new_pipeline_info.opener,
            event_loop,
            group,
            constellation.paint_proxy.clone(),
            webview_hidden,
            new_pipeline_info.load_data,
        );
        pipeline.target_snapshot_params = target_snapshot_params;
        pipeline.frame_name = frame_name;
        Ok(pipeline)
    }

    /// Creates a new `Pipeline`, after it has been spawned in its [`EventLoop`].
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new_already_spawned(
        id: PipelineId,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        opener: Option<BrowsingContextId>,
        event_loop: Rc<EventLoop>,
        group: BrowsingContextGroupRef,
        paint_proxy: PaintProxy,
        webview_hidden: bool,
        load_data: LoadData,
    ) -> Self {
        event_loop.add_webview(webview_id);
        event_loop.note_page(id, webview_id, &load_data.url);
        let pipeline = Self {
            id,
            browsing_context_id,
            webview_id,
            opener,
            event_loop,
            group,
            paint_proxy,
            url: load_data.url.clone(),
            children: vec![],
            animation_state: AnimationState::NoAnimationsPresent,
            document_callbacks_active: false,
            worker_callbacks_active: FxHashSet::default(),
            last_callbacks_active_sent_to_paint: false,
            load_data,
            target_snapshot_params: TargetSnapshotParams::default(),
            frame_name: None,
            history_state_id: None,
            completely_loaded: false,
            load_finished: false,
            title: String::new(),
            focus_sequence: FocusSequenceNumber::default(),
            // Assume that every new Pipeline has an active document until told otherwise.
            has_active_document: true,
            left_at: None,
            is_closing: false,
            is_edited: false,
            was_used: false,
            origin_details: None,
        };

        if webview_hidden {
            pipeline.send_throttle_messages(true);
        }
        pipeline.send_hidden_message(webview_hidden);

        pipeline
    }

    /// Let the `ScriptThread` for this [`Pipeline`] know that it has exited. If the `ScriptThread` hasn't
    /// panicked and is still alive, it will send a `PipelineExited` message back to the `Constellation`
    /// when it finishes cleaning up.
    ///
    /// Returns `true` if the channel is still alive or `false` otherwise.
    pub fn send_exit_message_to_script(&self, discard_bc: DiscardBrowsingContext) -> bool {
        debug!("{:?} Sending exit message to script", self.id);

        // Script thread handles shutting down layout, and layout handles shutting down the painter.
        // For now, if the script thread has failed, we give up on clean shutdown.
        let result = self
            .event_loop
            .send(ScriptThreadMessage::ExitPipeline(
                self.webview_id,
                self.id,
                discard_bc,
            ))
            .inspect_err(|error| warn!("Sending script exit message failed ({error})."));
        !matches!(result, Err(SendError::Disconnected))
    }

    /// Notify this pipeline of its activity.
    pub fn set_activity(&self, activity: DocumentActivity) {
        let msg = ScriptThreadMessage::SetDocumentActivity(self.id, activity);
        if let Err(e) = self.event_loop.send(msg) {
            warn!("Sending activity message failed ({}).", e);
        }
    }

    /// `Paint`'s view of a pipeline.
    pub fn to_sendable(&self) -> CompositionPipeline {
        CompositionPipeline {
            id: self.id,
            webview_id: self.webview_id,
        }
    }

    /// Add a new child browsing context.
    pub fn add_child(&mut self, browsing_context_id: BrowsingContextId) {
        self.children.push(browsing_context_id);
    }

    /// Remove a child browsing context.
    pub fn remove_child(&mut self, browsing_context_id: BrowsingContextId) {
        match self
            .children
            .iter()
            .position(|id| *id == browsing_context_id)
        {
            None => {
                warn!(
                    "Pipeline remove child already removed ({:?}).",
                    browsing_context_id
                )
            },
            Some(index) => {
                self.children.remove(index);
            },
        }
    }

    /// Set whether or not this [`Pipeline`] has an active document.
    pub(crate) fn set_has_active_document(&mut self, has_active_document: bool) {
        if self.has_active_document == has_active_document {
            return;
        }

        self.has_active_document = has_active_document;
        self.left_at = (!has_active_document).then(Instant::now);

        // If the active document has gone away, throttle the WebView.
        if !self.has_active_document {
            self.send_throttle_messages(true);
        }
    }

    /// Added for Sanderling: tells the page whether its tab is hidden, for `visibilitychange`.
    pub(crate) fn send_hidden_message(&self, is_hidden: bool) {
        if let Err(error) = self
            .event_loop
            .send(ScriptThreadMessage::SetHidden(self.id, is_hidden))
        {
            warn!("Sending SetHidden to script failed ({error}).");
        }
    }

    /// Set whether this [`Pipeline`] is throttled or unthrottled. If the Pipeline
    /// does not have an active Document, it will not be unthrottled until it does.
    pub(crate) fn send_throttle_messages(&self, throttled: bool) {
        // Never unthrottle Pipelines that do not have an active Document.
        let throttled = !self.has_active_document || throttled;

        if let Err(error) = self
            .event_loop
            .send(ScriptThreadMessage::SetThrottled(self.id, throttled))
        {
            warn!("Sending SetThrottled to script failed ({error}).");
        }
        self.paint_proxy.send(PaintMessage::SetThrottled(
            self.webview_id,
            self.id,
            throttled,
        ));
    }
}
