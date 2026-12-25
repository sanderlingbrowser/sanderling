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
use crate::values::computed::TimingFunction;
use crate::values::generics::easing::BeforeFlag;
use parking_lot::RwLock;
use servo_arc::Arc;

/// Where an animation is, in seconds.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct ScriptedTiming {
    /// The time of the timeline at which the animation was, or would have been, at zero.
    pub start_time: Option<f64>,
    /// The time at which the animation stands still, if it does.
    pub hold_time: Option<f64>,
    /// How many seconds of the animation pass in one second.
    pub playback_rate: f64,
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
}

impl ScriptedTiming {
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
        self.hold_time
            .or_else(|| Some((now - self.start_time?) * self.playback_rate))
    }

    /// Whether the animation has come to its end, in the direction in which it runs.
    pub fn has_ended(&self, now: f64) -> bool {
        if self.is_play_pending {
            return false;
        }
        self.current_time(now).is_some_and(|time| {
            self.playback_rate > 0. && time >= self.end_time()
                || self.playback_rate < 0. && time <= 0.
        })
    }

    /// Whether the picture changes with time.
    pub fn is_running(&self, now: f64) -> bool {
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
        if time < before || is_backwards && time == before {
            matches!(
                self.fill_mode,
                AnimationFillMode::Backwards | AnimationFillMode::Both
            )
            .then(|| (true, (time - self.delay).max(0.)))
        } else if time > after || !is_backwards && time == after {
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
        timing: SharedTiming,
    ) -> Self {
        Self {
            id,
            keyframes,
            composition,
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
            resolver,
            properties.clone(),
            count,
        ));
        self.properties = properties;
    }

    /// Adds the values that the properties have at a time.
    pub(super) fn add_values(&self, now: f64, map: &mut AnimationValueMap) {
        let Some(steps) = self.steps.as_deref().filter(|steps| steps.len() > 1) else {
            return;
        };
        let timing = self.timing.read();
        let Some((progress, _)) = timing.progress(now) else {
            return;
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
            map.insert(value.id().to_owned(), value);
        }
    }
}
