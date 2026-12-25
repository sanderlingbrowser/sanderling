/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: scrolling with the mouse wheel or the keyboard glides instead of jumping.

use std::time::{Duration, Instant};

use embedder_traits::PaintHitTestResult;
use servo_base::id::WebViewId;
use webrender_api::ExternalScrollId;
use webrender_api::units::{DevicePoint, DeviceVector2D};

use crate::painter::Painter;
use crate::refresh_driver::RefreshDriverObserver;

/// In this time about two thirds of what is left are scrolled. It starts out fast, so that the
/// page reacts at once, and 95% are done after three times as long.
const PACE: Duration = Duration::from_millis(45);

/// How far the first step goes, as nothing has been drawn yet that tells how long a frame takes.
const FIRST_STEP: Duration = Duration::from_millis(12);

/// While the wheel keeps turning, all of it scrolls what it started with, even if something else
/// that scrolls comes under the mouse.
const SAME_GESTURE: Duration = Duration::from_millis(300);

/// What scrolls.
#[derive(Clone)]
pub(crate) struct Target {
    pub hit_test_result: PaintHitTestResult,
    pub external_scroll_id: ExternalScrollId,
}

#[derive(Default)]
pub(crate) struct Glide {
    /// How far there is still to go.
    remaining: DeviceVector2D,
    pub point: DevicePoint,
    /// None until the first step has found it.
    pub target: Option<Target>,
    last_input: Option<Instant>,
    last_step: Option<Instant>,
    /// Whether the next update of the painter is to scroll.
    is_step_due: bool,
    /// Whether there is a [`GlideObserver`].
    pub is_observing: bool,
}

impl Glide {
    /// Goes further by this much. Without a target, it finds out what is at the point.
    pub fn add(&mut self, delta: DeviceVector2D, point: DevicePoint, target: Option<Target>) {
        let now = Instant::now();
        let is_same_gesture = self.point == point &&
            self.last_input
                .is_some_and(|last_input| now - last_input < SAME_GESTURE);
        self.last_input = Some(now);
        self.point = point;
        if target.is_some() || !is_same_gesture {
            self.target = target;
        }
        if !self.is_moving() {
            self.last_step = None;
            self.is_step_due = true;
        }
        // Turning around takes effect at once.
        if self.remaining.x * delta.x < 0.0 {
            self.remaining.x = 0.0;
        }
        if self.remaining.y * delta.y < 0.0 {
            self.remaining.y = 0.0;
        }
        self.remaining += delta;
    }

    pub fn is_moving(&self) -> bool {
        self.remaining != DeviceVector2D::zero()
    }

    pub fn stop(&mut self) {
        self.remaining = DeviceVector2D::zero();
        self.is_step_due = false;
    }

    pub fn request_step(&mut self) {
        self.is_step_due = self.is_moving();
    }

    /// How far to scroll now, if it is time to.
    pub fn step(&mut self, now: Instant) -> Option<DeviceVector2D> {
        if !std::mem::take(&mut self.is_step_due) || !self.is_moving() {
            return None;
        }
        let time = self
            .last_step
            .replace(now)
            .map_or(FIRST_STEP, |last_step| now - last_step);
        let share = 1.0 - (-time.as_secs_f32() / PACE.as_secs_f32()).exp();
        // In 64ths of a pixel, so that the steps add up to exactly the distance.
        let mut step = (self.remaining * share * 64.0).round() / 64.0;
        self.remaining -= step;
        if self.remaining.length() < 1.0 {
            step += self.remaining;
            self.remaining = DeviceVector2D::zero();
        }
        Some(step)
    }
}

/// Takes one step for every frame.
pub(crate) struct GlideObserver {
    pub webview_id: WebViewId,
}

impl RefreshDriverObserver for GlideObserver {
    fn frame_started(&self, painter: &mut Painter) -> bool {
        let Some(webview_renderer) = painter.webview_renderer_mut(self.webview_id) else {
            return false;
        };
        let glide = &mut webview_renderer.glide;
        glide.request_step();
        glide.is_observing = glide.is_moving();
        glide.is_observing
    }
}
