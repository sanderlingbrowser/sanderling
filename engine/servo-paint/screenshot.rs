/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use embedder_traits::{IS_AUTOMATED, ScreenshotCaptureError};
use euclid::{Point2D, Size2D};
use image::RgbaImage;
use log::error;
use rustc_hash::FxHashMap;
use servo_base::Epoch;
use servo_base::id::{PipelineId, WebViewId};
use webrender_api::units::{DeviceIntRect, DeviceRect};

use crate::paint::RepaintReason;
use crate::painter::Painter;

/// Added for Sanderling: how long a picture for an agent waits for a page to stop moving.
const LIMIT_FOR_REST: Duration = Duration::from_millis(300);
/// The same for a picture that an extension takes in the person's own browser.
const EXTENSION_LIMIT_FOR_REST: Duration = Duration::from_secs(1);

pub(crate) struct ScreenshotRequest {
    webview_id: WebViewId,
    rect: Option<DeviceRect>,
    callback: Box<dyn FnOnce(Result<RgbaImage, ScreenshotCaptureError>) + 'static>,
    phase: ScreenshotRequestPhase,
    /// Added for Sanderling.
    requested_at: Instant,
}

impl ScreenshotRequest {
    /// Added for Sanderling: there is always a frame to come on a page that keeps moving. For an
    /// agent, one that shows what the page had laid out when it was asked is then enough.
    fn can_use_current_frame(&self, renderer: &Painter) -> bool {
        let ScreenshotRequestPhase::WaitingOnFrame(pipelines) = &self.phase else {
            return false;
        };
        let limit = match IS_AUTOMATED.load(Ordering::Relaxed) {
            true => LIMIT_FOR_REST,
            false => EXTENSION_LIMIT_FOR_REST,
        };
        self.requested_at.elapsed() > limit &&
            pipelines
                .iter()
                .all(|(pipeline_id, epoch)| renderer.has_drawn(*pipeline_id, *epoch))
    }
}

/// Screenshots requests happen in three phases:
#[derive(PartialEq)]
pub(crate) enum ScreenshotRequestPhase {
    /// A request is sent to the Constellation, asking each Pipeline in a WebView,
    /// to report the display list epoch to render for the screenshot. Each Pipeline
    /// will wait to send an epoch that happens after the Pipeline is ready in a
    /// variety of ways:
    ///
    ///  - The `load` event has fired.
    ///  - All render blocking elements are no longer blocking the rendering.
    ///  - All images are loaded and displayed.
    ///  - All web fonts are loaded.
    ///  - The `reftest-wait` and `test-wait` classes have been removed from the root element.
    ///  - The rendering is up-to-date
    ///
    /// When all Pipelines have reported this epoch to the Constellation it sends a
    /// ScreenshotReadinessResponse back to the renderer.
    ConstellationRequest,
    /// The renderer has received the ScreenshotReadinessReponse from the Constellation
    /// and is now waiting for all display lists to be received from the Pipelines and
    /// sent to WebRender.
    WaitingOnPipelineDisplayLists(Rc<FxHashMap<PipelineId, Epoch>>),
    /// Once the renderer has received all of the Pipeline display lists necessary to take
    /// the screenshot and uploaded them to WebRender, it waits for an appropriate frame to
    /// be ready. Currently this just waits for the [`FrameDelayer`] to stop delaying frames
    /// and for there to be no pending WebRender frames (ones sent to WebRender that are not
    /// ready yet). Once that happens, and a potential extra repaint is triggered, the renderer
    /// will take the screenshot and fufill the request.
    WaitingOnFrame(Rc<FxHashMap<PipelineId, Epoch>>),
}

#[derive(Default)]
pub(crate) struct ScreenshotTaker {
    /// A vector of pending screenshots to be taken. These will be resolved once the
    /// pages have finished loading all content and the rendering reflects the finished
    /// state. See [`ScreenshotRequestPhase`] for more information.
    requests: RefCell<Vec<ScreenshotRequest>>,
}

impl ScreenshotTaker {
    pub(crate) fn has_requests(&self) -> bool {
        !self.requests.borrow().is_empty()
    }

    /// Sanderling: for a page that goes to another painter.
    pub(crate) fn take_requests(&self, webview_id: WebViewId) -> Vec<ScreenshotRequest> {
        let mut requests = self.requests.borrow_mut();
        requests
            .extract_if(.., |request| request.webview_id == webview_id)
            .collect()
    }

    pub(crate) fn put_requests(&self, requests: Vec<ScreenshotRequest>) {
        self.requests.borrow_mut().extend(requests);
    }

    pub(crate) fn request_screenshot(
        &self,
        webview_id: WebViewId,
        rect: Option<DeviceRect>,
        callback: Box<dyn FnOnce(Result<RgbaImage, ScreenshotCaptureError>) + 'static>,
    ) {
        self.requests.borrow_mut().push(ScreenshotRequest {
            webview_id,
            rect,
            callback,
            phase: ScreenshotRequestPhase::ConstellationRequest,
            requested_at: Instant::now(),
        });
    }

    pub(crate) fn handle_screenshot_readiness_reply(
        &self,
        webview_id: WebViewId,
        expected_epochs: FxHashMap<PipelineId, Epoch>,
        renderer: &Painter,
    ) {
        let expected_epochs = Rc::new(expected_epochs);

        for screenshot_request in self.requests.borrow_mut().iter_mut() {
            if screenshot_request.webview_id != webview_id ||
                screenshot_request.phase != ScreenshotRequestPhase::ConstellationRequest
            {
                continue;
            }
            screenshot_request.phase =
                ScreenshotRequestPhase::WaitingOnPipelineDisplayLists(expected_epochs.clone());
        }

        // Maybe when the message is received, the renderer already has the all of the necessary
        // display lists from the Pipelines. In that case, the renderer should move immediately
        // to the next phase of the screenshot state machine.
        self.prepare_screenshot_requests_for_render(renderer);
    }

    pub(crate) fn prepare_screenshot_requests_for_render(&self, renderer: &Painter) {
        let mut any_became_ready = false;

        for screenshot_request in self.requests.borrow_mut().iter_mut() {
            let ScreenshotRequestPhase::WaitingOnPipelineDisplayLists(pipelines) =
                &screenshot_request.phase
            else {
                continue;
            };

            let Some(webview) = renderer.webview_renderer(screenshot_request.webview_id) else {
                continue;
            };

            // Sanderling: the page before can still be the one that shows.
            if webview.is_holding_page() {
                continue;
            }

            if pipelines.iter().all(|(pipeline_id, expected_epoch)| {
                webview
                    .pipelines
                    .get(pipeline_id)
                    .and_then(|pipeline| pipeline.display_list_epoch)
                    .is_some_and(|epoch| epoch >= *expected_epoch)
            }) {
                screenshot_request.phase = ScreenshotRequestPhase::WaitingOnFrame(pipelines.clone());
                any_became_ready = true;
            }
        }

        // If there are now screenshots waiting on a frame, and there are no pending frames,
        // immediately trigger a repaint so that screenshots can be taken when the repaint
        // is done.
        if any_became_ready {
            self.maybe_trigger_paint_for_screenshot(renderer);
        }
    }

    pub(crate) fn maybe_trigger_paint_for_screenshot(&self, renderer: &Painter) {
        if renderer.has_pending_frames() {
            return;
        }

        if self.requests.borrow().iter().any(|screenshot_request| {
            matches!(
                screenshot_request.phase,
                ScreenshotRequestPhase::WaitingOnFrame(_)
            )
        }) {
            renderer.set_needs_repaint(RepaintReason::ReadyForScreenshot);
        }
    }

    pub(crate) fn maybe_take_screenshots(&self, renderer: &Painter) {
        let has_pending_frames = renderer.has_pending_frames();
        let mut requests = self.requests.borrow_mut();
        if requests.is_empty() {
            return;
        }

        // TODO: This can eventually just be `extract_if`. We need to have ownership
        // of the ScreenshotRequest in order to call the `FnOnce` callabck.
        let screenshots = requests.drain(..);
        *requests = screenshots
            .filter_map(|screenshot_request| {
                if !matches!(
                    screenshot_request.phase,
                    ScreenshotRequestPhase::WaitingOnFrame(_)
                ) {
                    return Some(screenshot_request);
                }
                if has_pending_frames && !screenshot_request.can_use_current_frame(renderer) {
                    return Some(screenshot_request);
                }

                let callback = screenshot_request.callback;
                let Some(webview_renderer) =
                    renderer.webview_renderer(screenshot_request.webview_id)
                else {
                    callback(Err(ScreenshotCaptureError::WebViewDoesNotExist));
                    return None;
                };

                let viewport_rect = webview_renderer.rect.to_i32();
                let viewport_size = viewport_rect.size();
                let rect = screenshot_request.rect.map_or(viewport_rect, |rect| {
                    // We need to convert to the bottom-left origin coordinate
                    // system used by OpenGL
                    // If dpi > 1, y can be computed to be -1 due to rounding issue, resulting in panic.
                    // https://github.com/servo/servo/issues/39306#issuecomment-3342204869
                    let x = rect.min.x as i32;
                    let y = 0.max(
                        (viewport_size.height as f32 - rect.min.y - rect.size().height) as i32,
                    );
                    let w = (rect.size().width as i32).min(viewport_size.width - x);
                    let h = (rect.size().height as i32).min(viewport_size.height - y);

                    DeviceIntRect::from_origin_and_size(Point2D::new(x, y), Size2D::new(w, h))
                });
                if let Err(error) = renderer.rendering_context.make_current() {
                    error!("Failed to make the rendering context current: {error:?}");
                }
                let result = renderer
                    .rendering_context
                    .read_to_image(rect)
                    .ok_or(ScreenshotCaptureError::CouldNotReadImage);
                callback(result);
                None
            })
            .collect();
    }
}
