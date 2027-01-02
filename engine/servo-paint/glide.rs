/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: scrolling with the mouse wheel or the keyboard glides instead of jumping. After a
//! swipe on a touchpad the page coasts, where the system does not see to that.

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

/// The same when the page coasts after a swipe. It starts as fast as the fingers were.
const COASTING_PACE: Duration = Duration::from_millis(325);

/// What is left when coasting is over. The page is so slow by then that it would seem to jerk.
const COASTING_END: f32 = 4.0;

/// How fast a swipe was is measured over this time before the fingers left the touchpad.
const SWIPE_END: Duration = Duration::from_millis(100);

/// Fingers that have not moved for this long have stopped.
const SWIPE_PAUSE: Duration = Duration::from_millis(50);

/// Steps that come in one go, because the browser was busy, must not count as a very fast swipe.
const SHORTEST_SWIPE: Duration = Duration::from_millis(16);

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
    is_coasting: bool,
    /// The last steps of a touchpad.
    swipe: Vec<(Instant, DeviceVector2D)>,
}

impl Glide {
    /// Goes further by this much. Without a target, it finds out what is at the point.
    pub fn add(&mut self, delta: DeviceVector2D, point: DevicePoint, target: Option<Target>) {
        self.stop_coasting();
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

    /// Takes note of a step of a touchpad, which has scrolled already.
    pub fn note_swipe(&mut self, delta: DeviceVector2D, at: Instant) {
        if delta == DeviceVector2D::zero() {
            return;
        }
        if self.swipe.last().is_some_and(|(last, last_delta)| {
            at.saturating_duration_since(*last) > SWIPE_PAUSE || last_delta.dot(delta) < 0.0
        }) {
            self.swipe.clear();
        }
        self.swipe
            .retain(|(time, _)| at.saturating_duration_since(*time) < SWIPE_END);
        self.swipe.push((at, delta));
    }

    /// Goes on as fast as the fingers were when they left the touchpad, and gets slower.
    pub fn coast(&mut self, point: DevicePoint, at: Instant) {
        let speed = speed_of(&std::mem::take(&mut self.swipe), at);
        let distance = speed * COASTING_PACE.as_secs_f32();
        if distance.length() < COASTING_END {
            return;
        }
        self.remaining = distance;
        self.is_coasting = true;
        self.point = point;
        self.target = None;
        self.last_input = None;
        self.last_step = None;
        self.is_step_due = true;
    }

    pub fn stop_coasting(&mut self) {
        if self.is_coasting {
            self.stop();
        }
    }

    pub fn is_moving(&self) -> bool {
        self.remaining != DeviceVector2D::zero()
    }

    pub fn stop(&mut self) {
        self.remaining = DeviceVector2D::zero();
        self.is_step_due = false;
        self.is_coasting = false;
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
        let pace = if self.is_coasting {
            COASTING_PACE
        } else {
            PACE
        };
        let share = 1.0 - (-time.as_secs_f32() / pace.as_secs_f32()).exp();
        // In 64ths of a pixel, so that the steps add up to exactly the distance.
        let mut step = (self.remaining * share * 64.0).round() / 64.0;
        self.remaining -= step;
        if self.is_coasting {
            if self.remaining.length() < COASTING_END {
                self.stop();
            }
        } else if self.remaining.length() < 1.0 {
            step += self.remaining;
            self.remaining = DeviceVector2D::zero();
        }
        Some(step)
    }
}

/// In pixels per second. Zero if the fingers had stopped before they were lifted.
fn speed_of(swipe: &[(Instant, DeviceVector2D)], lifted: Instant) -> DeviceVector2D {
    let [(first, _), steps @ ..] = swipe else {
        return DeviceVector2D::zero();
    };
    // The first step was made before its time, so only the others count.
    let Some((last, _)) = steps.last() else {
        return DeviceVector2D::zero();
    };
    if lifted.saturating_duration_since(*last) > SWIPE_PAUSE {
        return DeviceVector2D::zero();
    }
    let distance = steps
        .iter()
        .fold(DeviceVector2D::zero(), |sum, (_, delta)| sum + *delta);
    let time = last.saturating_duration_since(*first).max(SHORTEST_SWIPE);
    distance / time.as_secs_f32()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Swipes down with these steps, in pixels and milliseconds after the one before. Returns how
    /// far the page coasts if the fingers are lifted after another `pause`.
    fn distance(steps: &[(f32, u64)], pause: u64) -> f32 {
        let mut glide = Glide::default();
        let mut now = Instant::now();
        for (pixels, gap) in steps {
            now += Duration::from_millis(*gap);
            glide.note_swipe(DeviceVector2D::new(0.0, *pixels), now);
        }
        glide.coast(DevicePoint::zero(), now + Duration::from_millis(pause));
        glide.remaining.y
    }

    #[test]
    fn coasts_as_fast_as_the_fingers_were() {
        let pace = COASTING_PACE.as_secs_f32();
        let is_near = |distance: f32, speed: f32| (distance - speed * pace).abs() < 1.0;
        // However many steps it takes: 1000 pixels per second.
        assert!(is_near(distance(&[(8.0, 8); 30], 8), 1000.0));
        assert!(is_near(distance(&[(16.0, 16); 15], 16), 1000.0));
        assert!(is_near(distance(&[(-8.0, 8); 30], 8), -1000.0));
        // Only the end of the swipe counts.
        let slower = [[(30.0, 8); 30], [(4.0, 8); 30]].concat();
        assert!(is_near(distance(&slower, 8), 500.0));
        // Turning around does not take away from it.
        let back = [[(8.0, 8); 10], [(-8.0, 8); 10]].concat();
        assert!(is_near(distance(&back, 8), -1000.0));
        // Steps that come at once.
        assert!(distance(&[(8.0, 0); 5], 0) <= 32.0 / 0.016 * pace);
    }

    #[test]
    fn stays_when_the_fingers_had_stopped() {
        assert_eq!(distance(&[(8.0, 8); 30], 100), 0.0);
        assert_eq!(distance(&[(8.0, 8)], 8), 0.0);
        assert_eq!(distance(&[], 0), 0.0);
        // Very slow.
        assert_eq!(distance(&[(0.1, 16); 30], 8), 0.0);
    }

    #[test]
    fn coasting_gets_slower_and_ends() {
        let mut glide = Glide::default();
        let mut now = Instant::now();
        for _ in 0..20 {
            now += Duration::from_millis(8);
            glide.note_swipe(DeviceVector2D::new(0.0, 8.0), now);
        }
        glide.coast(DevicePoint::zero(), now);
        let (mut last, mut frames) = (f32::INFINITY, 0);
        while glide.is_moving() {
            now += Duration::from_millis(16);
            glide.request_step();
            let step = glide.step(now).unwrap().y;
            // The first step has a length of its own.
            assert!(
                step > 0.0 && (step <= last + 0.02 || frames < 2),
                "{step} after {last}"
            );
            last = step;
            frames += 1;
        }
        assert!((60..120).contains(&frames), "{frames} frames");
        assert!(!glide.is_coasting);
    }
}
