/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: animations that scripts start with `Element.animate()`.
//!
//! The script thread and the style threads share the timing of such an animation, so that
//! `pause()`, `currentTime = 0` and the like need no messages. Its keyframes are computed the
//! first time that the element gets a style.
//!
//! <https://drafts.csswg.org/web-animations-1/>

use crate::context::SharedStyleContext;
use crate::derives::*;
use crate::dom::TElement;
use crate::properties::animated_properties::{AnimationValue, AnimationValueMap};
use crate::properties::longhands::animation_composition::computed_value::single_value::T as AnimationComposition;
use crate::properties::longhands::animation_direction::computed_value::single_value::T as AnimationDirection;
use crate::properties::longhands::animation_fill_mode::computed_value::single_value::T as AnimationFillMode;
use crate::properties::{ComputedValues, PropertyDeclarationIdSet};
use crate::servo::animation::{AnimationValueOrReference, ComputedKeyframe, PropertyAnimation};
use crate::style_resolver::StyleResolverForElement;
use crate::stylesheets::keyframes_rule::KeyframesAnimation;
use crate::values::animated::{Animate, Procedure};
use crate::values::computed::TimingFunction;
use crate::values::generics::easing::BeforeFlag;
use parking_lot::RwLock;
use servo_arc::Arc;

/// How long a timeline that follows scrolling is, in the seconds of this file: one for a percent.
pub const PROGRESS_LENGTH: f64 = 100.;

/// What tells an animation the time.
#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq)]
pub enum TimelineTime {
    /// The time of the page.
    Document,
    /// How far something is scrolled, from 0 to [`PROGRESS_LENGTH`]. `None` if it cannot be
    /// scrolled, or if nobody has looked yet.
    Progress(Option<f64>),
    /// Nothing, so the animation does not move.
    Never,
}

/// Times as scripts or stylesheets give them. An animation that follows scrolling only uses how
/// they relate to each other.
#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
pub struct GivenTimes {
    /// Time before the first iteration.
    pub delay: f64,
    /// Time after the last iteration.
    pub end_delay: f64,
    /// The duration of an iteration. `None` is `auto`.
    pub duration: Option<f64>,
}

bitflags::bitflags! {
    /// What a script has set of an animation of a stylesheet, so that changes of the property of the
    /// same name do nothing any more.
    ///
    /// <https://drafts.csswg.org/css-animations-2/#animations>
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct SetByScript: u8 {
        /// `animation-play-state`
        const PLAY_STATE = 1 << 0;
        /// `animation-duration`
        const DURATION = 1 << 1;
        /// `animation-delay`
        const DELAY = 1 << 2;
        /// `animation-iteration-count`
        const ITERATIONS = 1 << 3;
        /// `animation-direction`
        const DIRECTION = 1 << 4;
        /// `animation-fill-mode`
        const FILL_MODE = 1 << 5;
        /// All but the first one, if the animation has got another effect.
        const EFFECT = Self::DURATION.bits() | Self::DELAY.bits() | Self::ITERATIONS.bits()
            | Self::DIRECTION.bits() | Self::FILL_MODE.bits();
    }
}

/// Where an animation is, in seconds.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct ScriptedTiming {
    /// What the animation follows.
    pub timeline: TimelineTime,
    /// The part of a timeline that follows scrolling in which the animation runs.
    pub range: (f64, f64),
    /// Whether `start_time` is where that part begins, also if that changes.
    pub is_aligned: bool,
    /// Whether what the animation follows is scrolled as far as it goes, in any direction.
    pub is_at_edge: bool,
    /// Whether the animation stops as soon as its timeline says where it is.
    pub is_pause_pending: bool,
    /// The times that the ones below come from.
    pub given: GivenTimes,
    /// The time of the timeline at which the animation was, or would have been, at zero.
    pub start_time: Option<f64>,
    /// The time at which the animation stands still, if it does.
    pub hold_time: Option<f64>,
    /// How many seconds of the animation pass in one second.
    pub playback_rate: f64,
    /// What `playback_rate` will be once the animation has started.
    pub pending_rate: Option<f64>,
    /// Whether the animation starts to run at the next frame.
    pub is_play_pending: bool,
    /// Time before the first iteration.
    pub delay: f64,
    /// Time after the last iteration.
    pub end_delay: f64,
    /// The duration of an iteration.
    pub duration: f64,
    /// How many iterations there are. Can be infinite.
    pub iterations: f64,
    /// Where in the first iteration the animation begins.
    pub iteration_start: f64,
    /// Which iterations run backwards.
    pub direction: AnimationDirection,
    /// Whether there is an effect before and after the iterations.
    pub fill_mode: AnimationFillMode,
    /// The timing function for each whole iteration.
    pub easing: TimingFunction,
    /// What stylesheets cannot change any more.
    #[ignore_malloc_size_of = "Has no heap memory"]
    pub set_by_script: SetByScript,
}

impl ScriptedTiming {
    /// Whether the time stands still because a script wants it to, also after the end.
    pub fn is_paused(&self) -> bool {
        self.is_pause_pending
            || (self.start_time.is_none() && self.hold_time.is_some() && !self.is_play_pending)
    }

    /// An animation that is nowhere yet.
    pub fn idle() -> Self {
        Self {
            timeline: TimelineTime::Document,
            range: (0., PROGRESS_LENGTH),
            is_aligned: false,
            is_at_edge: false,
            is_pause_pending: false,
            given: GivenTimes::default(),
            start_time: None,
            hold_time: None,
            playback_rate: 1.,
            pending_rate: None,
            is_play_pending: false,
            delay: 0.,
            end_delay: 0.,
            duration: 0.,
            iterations: 1.,
            iteration_start: 0.,
            direction: AnimationDirection::Normal,
            fill_mode: AnimationFillMode::None,
            easing: TimingFunction::Keyword(crate::values::generics::easing::TimingKeyword::Linear),
            set_by_script: SetByScript::empty(),
        }
    }

    /// Whether scrolling moves the animation, not time.
    pub fn follows_progress(&self) -> bool {
        matches!(self.timeline, TimelineTime::Progress(_))
    }

    /// The time of the timeline, if it has one.
    pub fn timeline_time(&self, now: f64) -> Option<f64> {
        match self.timeline {
            TimelineTime::Document => Some(now),
            TimelineTime::Progress(time) => time,
            TimelineTime::Never => None,
        }
    }

    /// Takes other times, and works out the ones to use.
    ///
    /// <https://drafts.csswg.org/web-animations-2/#normalize-specified-timing>
    pub fn set_given(&mut self, given: GivenTimes) {
        self.given = given;
        self.normalize();
    }

    /// Brings the times to the length of the timeline.
    pub fn normalize(&mut self) {
        let given = self.given;
        if !self.follows_progress() {
            self.delay = given.delay;
            self.end_delay = given.end_delay;
            self.duration = given.duration.unwrap_or_default();
            return;
        }
        let length = (self.range.1 - self.range.0).max(0.);
        let is_countable = self.iterations > 0. && self.iterations.is_finite();
        let all = given.duration.map(|duration| {
            let active = if duration == 0. { 0. } else { duration * self.iterations };
            (duration, given.delay + active + given.end_delay)
        });
        (self.delay, self.end_delay, self.duration) = match all {
            Some((duration, all)) if all.is_finite() => {
                let scale = if all > 0. { length / all } else { 0. };
                (given.delay * scale, given.end_delay * scale, duration * scale)
            },
            _ if is_countable => (0., 0., length / self.iterations),
            _ => (0., 0., 0.),
        };
    }

    /// Takes over where scrolling has brought the timeline, and where the animation begins and ends
    /// on it. Returns whether that makes a difference, and whether the animation has started to run.
    ///
    /// <https://drafts.csswg.org/web-animations-2/#auto-aligning-start-time>
    pub fn follow(
        &mut self,
        time: Option<f64>,
        range: (f64, f64),
        is_at_edge: bool,
    ) -> (bool, bool) {
        let state = |timing: &Self| {
            let times = (timing.start_time, timing.hold_time);
            (timing.timeline, timing.range, timing.is_at_edge, times)
        };
        let old = state(self);
        let was_pending = self.is_play_pending;
        self.look(time, range, is_at_edge);
        if let Some(time) = time {
            // It was sent beyond its end, and stays there until one scrolls back.
            if !self.is_play_pending
                && self.hold_time.is_some()
                && let Some(start) = self.start_time
                && !self.is_beyond((time - start) * self.playback_rate)
            {
                self.hold_time = None;
            }
            let is_still = self.hold_time.is_some() && !self.is_play_pending;
            if self.is_aligned && !is_still && (self.is_play_pending || self.start_time.is_some()) {
                self.playback_rate = self.effective_rate();
                self.pending_rate = None;
                let is_backwards = self.playback_rate < 0.;
                self.start_time = Some(if is_backwards { range.1 } else { range.0 });
                self.hold_time = None;
            }
            if self.is_play_pending {
                self.start(time);
                if std::mem::take(&mut self.is_pause_pending) {
                    self.hold_time = self.current_time(time);
                    self.start_time = None;
                }
            }
        }
        (old != state(self), was_pending && !self.is_play_pending)
    }

    /// Takes over where scrolling has brought the timeline, but does not start anything.
    pub fn look(&mut self, time: Option<f64>, range: (f64, f64), is_at_edge: bool) {
        self.timeline = TimelineTime::Progress(time);
        self.range = range;
        self.is_at_edge = is_at_edge;
        self.normalize();
    }

    /// The playback rate that has been asked for last.
    pub fn effective_rate(&self) -> f64 {
        self.pending_rate.unwrap_or(self.playback_rate)
    }

    /// Whether a time is at the end or after it, in the direction in which the animation runs.
    fn is_beyond(&self, time: f64) -> bool {
        self.playback_rate > 0. && time >= self.end_time() || self.playback_rate < 0. && time <= 0.
    }

    /// Starts an animation that has waited for it. `now` is the time of the timeline.
    ///
    /// <https://drafts.csswg.org/web-animations-1/#playing-an-animation-section>
    pub fn start(&mut self, now: f64) {
        self.is_play_pending = false;
        let old_rate = self.playback_rate;
        self.playback_rate = self.effective_rate();
        let has_other_rate = self.pending_rate.take().is_some();
        let time = match (self.hold_time, self.start_time) {
            (Some(time), _) => time,
            (None, Some(_)) if !has_other_rate => return,
            (None, Some(start)) => (now - start) * old_rate,
            (None, None) => 0.,
        };
        if self.playback_rate == 0. {
            self.start_time = Some(now);
            self.hold_time = Some(time);
            return;
        }
        self.start_time = Some(now - time / self.playback_rate);
        let is_far = self.follows_progress() && (time > self.end_time() || time < 0.);
        self.hold_time = Some(time).filter(|time| is_far && self.is_beyond(*time));
    }

    /// Lets the animation follow something else from now on.
    ///
    /// <https://drafts.csswg.org/web-animations-2/#setting-the-timeline>
    pub fn set_timeline(&mut self, timeline: TimelineTime, now: f64) {
        let did_follow = self.follows_progress();
        let old_end = self.end_time();
        let old_time = self.current_time(now).map(|time| {
            if self.hold_time.is_some() {
                time
            } else if self.playback_rate < 0. {
                time.max(0.)
            } else {
                time.min(old_end)
            }
        });
        let progress = old_time.map(|time| if old_end > 0. { time / old_end } else { 0. });
        let is_idle = old_time.is_none() && self.start_time.is_none() && !self.is_play_pending;
        let is_paused = self.is_pause_pending
            || !self.is_play_pending && self.start_time.is_none() && old_time.is_some();

        self.timeline = timeline;
        self.is_at_edge = false;
        self.range = (0., PROGRESS_LENGTH);
        self.normalize();
        let end = self.end_time();
        let from_progress = progress.map(|progress| {
            if end.is_finite() {
                progress * end
            } else {
                old_time.unwrap_or_default()
            }
        });
        if self.follows_progress() {
            if is_idle {
                return;
            }
            if is_paused {
                // It stays where it is.
                self.hold_time = from_progress;
                self.is_aligned = false;
                if self.is_play_pending && self.hold_time.is_none() {
                    self.is_aligned = true;
                }
            } else {
                self.is_aligned = true;
                self.is_play_pending = true;
                self.start_time = None;
                self.hold_time = None;
            }
        } else if did_follow {
            self.is_aligned = false;
            self.is_pause_pending = false;
            let Some(time) = from_progress else {
                // It never got anywhere, so it starts now.
                if self.is_play_pending {
                    self.hold_time = Some(0.);
                }
                return;
            };
            match self.timeline_time(now) {
                Some(now) if !is_paused && self.playback_rate != 0. => {
                    self.start_time = Some(now - time / self.playback_rate);
                    self.hold_time = None;
                    self.is_play_pending = false;
                },
                _ => {
                    self.hold_time = Some(time);
                    self.start_time = None;
                    self.is_play_pending = false;
                },
            }
        } else if timeline == TimelineTime::Never && !is_idle {
            self.hold_time = Some(old_time.unwrap_or_default());
            self.start_time = None;
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#active-duration>
    pub fn active_duration(&self) -> f64 {
        if self.duration == 0. || self.iterations == 0. {
            0.
        } else {
            self.duration * self.iterations
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#end-time>
    pub fn end_time(&self) -> f64 {
        (self.delay + self.active_duration() + self.end_delay).max(0.)
    }

    /// <https://drafts.csswg.org/web-animations-1/#the-current-time-of-an-animation>
    pub fn current_time(&self, now: f64) -> Option<f64> {
        self.hold_time.or_else(|| {
            let time = (self.timeline_time(now)? - self.start_time?) * self.playback_rate;
            // Rounding must not keep it from its end.
            let end = self.end_time();
            let is_end = self.follows_progress() && (time - end).abs() < 1e-9 * PROGRESS_LENGTH;
            Some(if is_end { end } else { time })
        })
    }

    /// Whether the end of the animation is where one cannot scroll any further. It is still in
    /// effect there.
    ///
    /// <https://drafts.csswg.org/web-animations-2/#at-progress-timeline-boundary>
    fn is_at_boundary(&self) -> bool {
        self.is_at_edge && self.follows_progress()
    }

    /// Whether the time after the last iteration has come, or the time before the first one if the
    /// animation runs backwards.
    pub fn is_over(&self, now: f64) -> bool {
        if !self.follows_progress() {
            return self.has_ended(now);
        }
        let Some(time) = self.current_time(now).filter(|_| !self.is_play_pending) else {
            return false;
        };
        let end = self.delay + self.active_duration();
        time > end || time == end && self.playback_rate >= 0. && !self.is_at_boundary()
    }

    /// Whether the animation has come to its end, in the direction in which it runs.
    pub fn has_ended(&self, now: f64) -> bool {
        // One that is sent to its end has ended, even if its timeline has not said where it is.
        let is_sent = self.follows_progress() && self.hold_time.is_some() && !self.is_pause_pending;
        if self.is_play_pending && !is_sent {
            return false;
        }
        self.current_time(now).is_some_and(|time| {
            self.playback_rate > 0. && time >= self.end_time()
                || self.playback_rate < 0. && time <= 0.
        })
    }

    /// Whether the time before the first iteration is over.
    pub fn has_started(&self, now: f64) -> bool {
        self.current_time(now)
            .is_some_and(|time| time >= self.delay)
    }

    /// Whether the animation has an effect, or will have one.
    ///
    /// <https://drafts.csswg.org/web-animations-1/#relevant-animations-section>
    pub fn is_relevant(&self, now: f64) -> bool {
        self.is_play_pending
            || self.is_in_effect(now)
            || self.current_time(now).is_some() && !self.has_ended(now)
    }

    /// Stops it where it is, or lets it go on.
    pub fn set_paused(&mut self, is_paused: bool, now: f64) {
        if self.follows_progress() {
            // It looks at how far something is scrolled first.
            if is_paused {
                if self.start_time.is_some() || self.is_play_pending {
                    self.is_pause_pending = true;
                    self.is_play_pending = true;
                }
                return;
            }
            if !is_paused {
                self.is_pause_pending = false;
                if self.hold_time.is_some() {
                    self.is_aligned = true;
                    self.is_play_pending = true;
                    self.start_time = None;
                }
                return;
            }
        }
        let Some(time) = self.current_time(now) else {
            return;
        };
        if is_paused {
            self.hold_time = Some(time);
            self.start_time = None;
            self.is_play_pending = false;
        } else if self.start_time.is_none() && self.playback_rate != 0. {
            if let Some(now) = self.timeline_time(now) {
                self.hold_time = None;
                self.start_time = Some(now - time / self.playback_rate);
            }
        }
    }

    /// Whether the picture changes with time.
    pub fn is_running(&self, now: f64) -> bool {
        // Scrolling asks for pictures itself.
        if self.timeline != TimelineTime::Document {
            return false;
        }
        self.is_play_pending
            || self.start_time.is_some() && self.hold_time.is_none() && !self.has_ended(now)
    }

    /// Whether the animation is before or after its iterations, and the time within them.
    /// `None` if it has no effect.
    ///
    /// <https://drafts.csswg.org/web-animations-1/#calculating-the-active-time>
    fn active_time(&self, now: f64) -> Option<(bool, f64)> {
        let time = self.current_time(now)?;
        let end = self.end_time();
        let is_backwards = self.playback_rate < 0.;
        let before = self.delay.min(end).max(0.);
        let after = (self.delay + self.active_duration()).min(end).max(0.);
        if time < before || is_backwards && time == before && !self.is_at_boundary() {
            matches!(
                self.fill_mode,
                AnimationFillMode::Backwards | AnimationFillMode::Both
            )
            .then(|| (true, (time - self.delay).max(0.)))
        } else if time > after || !is_backwards && time == after && !self.is_at_boundary() {
            matches!(
                self.fill_mode,
                AnimationFillMode::Forwards | AnimationFillMode::Both
            )
            .then(|| {
                let active = (time - self.delay).min(self.active_duration()).max(0.);
                (false, active)
            })
        } else {
            Some((false, time - self.delay))
        }
    }

    /// Whether this has an effect on its element.
    pub fn is_in_effect(&self, now: f64) -> bool {
        self.active_time(now).is_some()
    }

    /// How far the animation is between its first and its last keyframe, and the iteration.
    ///
    /// <https://drafts.csswg.org/web-animations-1/#calculating-the-transformed-progress>
    pub fn progress(&self, now: f64) -> Option<(f64, f64)> {
        let (is_before, active) = self.active_time(now)?;
        let is_at_end = !is_before && active == self.active_duration();
        let overall = self.iteration_start
            + if self.duration == 0. {
                if is_before { 0. } else { self.iterations }
            } else if is_at_end {
                // Not what rounding makes of it.
                self.iterations
            } else {
                active / self.duration
            };
        let mut simple = if overall.is_infinite() {
            self.iteration_start % 1.
        } else {
            overall % 1.
        };
        if simple == 0. && is_at_end && self.iterations != 0. {
            simple = 1.;
        }
        let iteration = if is_at_end && self.iterations.is_infinite() {
            f64::INFINITY
        } else if simple == 1. {
            overall.floor() - 1.
        } else {
            overall.floor()
        };
        let is_odd = iteration.is_finite() && iteration % 2. == 1.;
        let is_reversed = match self.direction {
            AnimationDirection::Normal => false,
            AnimationDirection::Reverse => true,
            AnimationDirection::Alternate => is_odd,
            AnimationDirection::AlternateReverse => !is_odd,
        };
        let directed = if is_reversed { 1. - simple } else { simple };
        let before = if is_before != is_reversed && is_before {
            BeforeFlag::Set
        } else {
            BeforeFlag::Unset
        };
        let epsilon = 1. / (200. * self.duration.max(0.001));
        Some((
            self.easing.calculate_output(directed, before, epsilon),
            iteration,
        ))
    }
}

/// The timing of an animation, for the script thread and the style threads.
pub type SharedTiming = std::sync::Arc<RwLock<ScriptedTiming>>;

/// An animation that a script has started.
#[derive(Clone, MallocSizeOf)]
pub struct ScriptedAnimation {
    /// Tells it from others.
    pub id: u64,
    /// The keyframes as the script gave them.
    #[ignore_malloc_size_of = "Arc"]
    keyframes: std::sync::Arc<KeyframesAnimation>,
    /// How values combine with those of the element, for keyframes that do not say it.
    composition: AnimationComposition,
    /// Whether each iteration builds on the one before.
    iterations_accumulate: bool,
    /// Where the animation is.
    #[ignore_malloc_size_of = "Arc"]
    pub timing: SharedTiming,
    /// The keyframes with values that can be interpolated.
    steps: Option<Box<[ComputedKeyframe]>>,
    /// The properties that change.
    properties: PropertyDeclarationIdSet,
}

impl std::fmt::Debug for ScriptedAnimation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter
            .debug_struct("ScriptedAnimation")
            .field("id", &self.id)
            .field("timing", &*self.timing.read())
            .finish()
    }
}

impl ScriptedAnimation {
    /// `keyframes` must be sorted.
    pub fn new(
        id: u64,
        keyframes: std::sync::Arc<KeyframesAnimation>,
        composition: AnimationComposition,
        iterations_accumulate: bool,
        timing: SharedTiming,
    ) -> Self {
        Self {
            id,
            keyframes,
            composition,
            iterations_accumulate,
            timing,
            steps: None,
            properties: Default::default(),
        }
    }

    /// Whether its keyframes have not been computed yet.
    pub fn is_new(&self) -> bool {
        self.steps.is_none()
    }

    /// Whether this changes all that the other one does.
    pub fn covers(&self, other: &Self) -> bool {
        !other.is_new() && other.properties.iter().all(|id| self.properties.contains(id))
    }

    pub(super) fn compute<E: TElement>(
        &mut self,
        element: E,
        context: &SharedStyleContext,
        style: &Arc<ComputedValues>,
        resolver: &mut StyleResolverForElement<E>,
    ) {
        let mut properties = PropertyDeclarationIdSet::default();
        let mut count = 0;
        for property in self.keyframes.properties_changed.iter() {
            if properties.insert(property.to_physical(style.writing_mode)) {
                count += 1;
            }
        }
        self.steps = Some(ComputedKeyframe::generate_for_keyframes(
            element,
            &self.keyframes,
            context,
            style,
            TimingFunction::Keyword(crate::values::generics::easing::TimingKeyword::Linear),
            self.composition,
            self.iterations_accumulate,
            resolver,
            properties.clone(),
            count,
        ));
        self.properties = properties;
    }

    /// Adds the values that the properties have at a time.
    pub(super) fn add_values(&self, now: f64, map: &mut AnimationValueMap) {
        if let Some(steps) = self.steps.as_deref() {
            add_values(steps, &self.timing.read(), now, map);
        }
    }
}

/// Adds the values that the properties in the keyframes have at a time.
pub(super) fn add_values(
    steps: &[ComputedKeyframe],
    timing: &ScriptedTiming,
    now: f64,
    map: &mut AnimationValueMap,
) {
    if steps.len() < 2 {
        return;
    }
    let Some((progress, iteration)) = timing.progress(now) else {
        return;
    };
    // https://drafts.csswg.org/web-animations-1/#effect-accumulation-section
    let own_values = steps
        .last()
        .and_then(|step| step.own_values.as_deref())
        .filter(|_| iteration.is_finite() && iteration >= 1.);
    let accumulated = |index: usize, value: AnimationValue| {
        let Some(last) = own_values.and_then(|values| values.get(index)) else {
            return value;
        };
        let count = iteration.min(u32::MAX as f64) as u64;
        last.animate(&value, Procedure::Accumulate { count })
            .unwrap_or(value)
    };
    // Timing functions can go beyond the first and last keyframe.
    for index in 0..steps[0].values.len() {
        let value_at = |step: &ComputedKeyframe| match &step.values[index] {
            AnimationValueOrReference::AnimationValue(value) => Some(value.clone()),
            AnimationValueOrReference::NotDefinedHere(..) => None,
        };
        let mut from: Option<(&ComputedKeyframe, AnimationValue)> = None;
        let mut to = None;
        for step in steps {
            let Some(value) = value_at(step) else {
                continue;
            };
            if from.is_none() || step.start_percentage <= progress && step.start_percentage < 1.
            {
                from = Some((step, value));
            } else {
                to = Some((step, value));
                break;
            }
        }
        let (Some((start, from)), Some((end, to))) = (from, to) else {
            continue;
        };
        let length = end.start_percentage - start.start_percentage;
        if length <= 0. {
            let to = accumulated(index, to);
            map.insert(to.id().to_owned(), to);
            continue;
        }
        let value = PropertyAnimation {
            from,
            to,
            timing_function: start.timing_function.clone(),
            duration: (length * timing.duration).max(0.001),
        }
        .calculate_value((progress - start.start_percentage) / length);
        let value = accumulated(index, value);
        map.insert(value.id().to_owned(), value);
    }
}
