/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;
use std::time::Instant;

use euclid::Scale;
use paint_api::display_list::{PaintTimingInfo, ScrollTree, ScrollType};
use paint_api::scroll_bars::ScrollBar;
use paint_api::{CompositionPipeline, PipelineExitSource, VisibleArea};
use rustc_hash::FxHashMap;
use servo_base::Epoch;
use servo_base::id::{ContainerTimingID, LCPCandidateID, PipelineId, ScrollTreeNodeId};
use style_traits::CSSPixel;
use webrender_api::units::{DevicePixel, LayoutRect, LayoutVector2D};
use webrender_api::{Epoch as WebRenderEpoch, ExternalScrollId, PipelineId as WebRenderPipelineId};

use crate::painter::PaintMetricState;
use crate::web_content_animation::PipelineAnimations;

pub(crate) struct PipelineDetails {
    /// The pipeline associated with this PipelineDetails object.
    pub pipeline: Option<CompositionPipeline>,

    /// The id of the parent pipeline, if any.
    pub parent_pipeline_id: Option<PipelineId>,

    /// The ids of the child pipelines for this pipeline.
    pub children: Vec<PipelineId>,

    /// A map of `<iframe>` [`PipelineId`]s to their rectangle and containing [`ScrollTreeNodeId`].
    /// This can be used to translate from coordinates within an `<iframe>` to root WebView
    /// coordinates.
    pub iframes: FxHashMap<WebRenderPipelineId, (ScrollTreeNodeId, LayoutRect)>,

    /// Whether animations are running
    pub animations_running: bool,

    /// Whether there are animation callbacks
    pub animation_callbacks_running: bool,

    /// Whether to use less resources by stopping animations.
    pub throttled: bool,

    /// The `Paint`-side [ScrollTree]. This is used to allow finding and scrolling
    /// nodes in `Paint` before forwarding new offsets to WebRender.
    pub scroll_tree: ScrollTree,

    /// Sanderling: the scroll bars in the current display list.
    pub scroll_bars: Vec<ScrollBar>,

    /// The paint metric status of the first paint.
    pub first_paint_metric: PaintMetricState,

    /// The paint metric status of the first contentful paint.
    pub first_contentful_paint_metric: PaintMetricState,

    /// LCP candidates waiting to be presented, in order by [WebRenderEpoch]
    pub lcp_candidates: VecDeque<(WebRenderEpoch, (LCPCandidateID, usize), PaintTimingInfo)>,

    /// Container Timing updates waiting to be presented, in order by [WebRenderEpoch].
    pub container_timing_candidates: VecDeque<(WebRenderEpoch, Vec<ContainerTimingID>)>,

    /// Added for Sanderling: the display list whose painting a view transition waits for.
    pub old_transition_pictures: Option<(WebRenderEpoch, u64)>,

    /// Added for Sanderling: whether the last display list shows a view transition. Its pictures are
    /// gone when the page has been left.
    pub shows_view_transition: bool,

    /// The CSS pixel to device pixel scale of the viewport of this pipeline, including
    /// page zoom, but not including any pinch zoom amount. This is used to detect
    /// situations where the current display list is for an old scale.
    pub viewport_scale: Option<Scale<f32, CSSPixel, DevicePixel>>,

    /// Which parts of Servo have reported that this `Pipeline` has exited. Only when all
    /// have done so will it be discarded.
    pub exited: PipelineExitSource,

    /// The [`Epoch`] of the latest display list received for this `Pipeline` or `None` if no
    /// display list has been received.
    pub display_list_epoch: Option<Epoch>,

    /// Added for Sanderling: that of the last display list. Later ones came without a list.
    pub last_list_epoch: Option<Epoch>,

    /// Sanderling: whether there was a display list from layout, not only the empty first one.
    pub has_display_list: bool,

    /// Sanderling: when there was something to see for the first time.
    pub has_content_since: Option<Instant>,

    /// Sanderling: whether the visible part of the page is complete, with its pictures.
    pub visible_area: VisibleArea,

    /// Sanderling: whether this has been the page of its tab. A new page can have its first layout
    /// before that.
    pub was_opened: bool,

    /// Paint-driven animations associated with this [`PipelineDetails`]. Currently only text caret
    /// is handled this way.
    ///
    /// Note: This does not manage animations and transitions from CSS or for user input
    /// interaction.
    pub animations: PipelineAnimations,
}

impl PipelineDetails {
    pub(crate) fn animation_callbacks_running(&self) -> bool {
        self.animation_callbacks_running
    }

    pub(crate) fn animating(&self) -> bool {
        !self.throttled && (self.animation_callbacks_running || self.animations_running)
    }
}

impl PipelineDetails {
    pub(crate) fn new() -> PipelineDetails {
        PipelineDetails {
            pipeline: None,
            parent_pipeline_id: None,
            children: Default::default(),
            iframes: Default::default(),
            viewport_scale: None,
            animations_running: false,
            animation_callbacks_running: false,
            throttled: false,
            scroll_tree: ScrollTree::default(),
            scroll_bars: Vec::new(),
            first_paint_metric: PaintMetricState::Waiting,
            first_contentful_paint_metric: PaintMetricState::Waiting,
            lcp_candidates: VecDeque::new(),
            container_timing_candidates: VecDeque::new(),
            old_transition_pictures: None,
            shows_view_transition: false,
            exited: PipelineExitSource::empty(),
            display_list_epoch: None,
            last_list_epoch: None,
            has_display_list: false,
            has_content_since: None,
            visible_area: VisibleArea::default(),
            was_opened: false,
            animations: Default::default(),
        }
    }

    pub(crate) fn install_new_scroll_tree_and_iframes(
        &mut self,
        new_scroll_tree: ScrollTree,
        iframes: FxHashMap<WebRenderPipelineId, (ScrollTreeNodeId, LayoutRect)>,
        early_scroll: Option<(ExternalScrollId, LayoutVector2D)>,
    ) {
        let old_scroll_offsets = self.scroll_tree.scroll_positions();
        self.scroll_tree = new_scroll_tree;
        self.scroll_tree.set_all_scroll_offsets(&old_scroll_offsets);
        // Sanderling: together with the display list. A frame between the two would show an empty
        // place, as the old place is not in the list any more.
        if let Some((id, offset)) = early_scroll {
            self.scroll_tree.set_scroll_offset_for_node_with_external_scroll_id(
                id,
                offset,
                ScrollType::Script,
            );
        }
        self.iframes = iframes;
    }
}
