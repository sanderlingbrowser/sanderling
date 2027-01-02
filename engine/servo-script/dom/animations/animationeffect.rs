/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::{
    AnimationEffectMethods, ComputedEffectTiming, EffectTiming, FillMode, OptionalEffectTiming,
    PlaybackDirection,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::Reflector;
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use style::computed_values::animation_direction::single_value::T as AnimationDirection;
use style::computed_values::animation_fill_mode::single_value::T as AnimationFillMode;
use style::parser::Parse;
use style::servo::scripted_animation::{GivenTimes, ScriptedTiming, SetByScript};
use style::stylesheets::CssRuleType;
use style::values::computed::ToComputedValue;
use style::values::generics::easing::TimingKeyword;
use style::values::specified::TimingFunction;
use style_traits::{ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Window;
use crate::dom::animation::Animation;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::codegen::UnionTypes::{
    UnrestrictedDoubleOrCSSNumericValue, UnrestrictedDoubleOrCSSNumericValueOrString as Duration,
    UnrestrictedDoubleOrString,
};
use crate::dom::cssunitvalue::CSSUnitValue;

/// <https://drafts.csswg.org/web-animations-1/#animationeffect>
#[dom_struct]
pub(crate) struct AnimationEffect {
    reflector: Reflector,

    /// The window that this `AnimationEffect` was constructed in.
    window: Dom<Window>,

    specified_timing_properties: DomRefCell<SpecifiedTimingProperties>,

    /// The animation that plays this.
    animation: MutNullableDom<Animation>,
}

#[derive(Clone, JSTraceable, MallocSizeOf)]
struct SpecifiedTimingProperties {
    /// <https://drafts.csswg.org/web-animations-1/#start-delay>
    start_delay: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#end-delay>
    end_delay: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#fill-mode>
    fill_mode: FillMode,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-count>
    iteration_count: f64,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-start>
    iteration_start: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-duration>
    iteration_duration: IterationDurationOrAuto,

    /// <https://drafts.csswg.org/web-animations-1/#playback-direction>
    playback_direction: PlaybackDirection,

    /// <https://drafts.csswg.org/css-easing-2/#easing-function>
    #[no_trace]
    easing_function: TimingFunction,
}

impl AnimationEffect {
    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            reflector: Reflector::new(),
            window: Dom::from_ref(window),
            animation: Default::default(),

            // The default values of the timing properties specified here don't matter.
            // There is no way to construct a AnimationEffect without subsequently initializing them,
            // even if they're not passed to the constructor.
            specified_timing_properties: DomRefCell::new(SpecifiedTimingProperties {
                start_delay: Default::default(),
                end_delay: Default::default(),
                fill_mode: FillMode::Auto,
                iteration_count: 1.,
                iteration_start: Default::default(),
                iteration_duration: IterationDurationOrAuto::Auto,
                playback_direction: PlaybackDirection::Normal,
                easing_function: TimingFunction::Keyword(TimingKeyword::Linear),
            }),
        }
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn set_animation(&self, animation: Option<&Animation>) {
        self.animation.set(animation);
    }

    pub(crate) fn animation(&self) -> Option<DomRoot<Animation>> {
        self.animation.get()
    }

    /// Writes the timing properties down for the style threads, in seconds.
    pub(crate) fn write_timing(&self, timing: &mut ScriptedTiming) {
        let specified = self.specified_timing_properties.borrow();
        timing.iterations = specified.iteration_count;
        timing.iteration_start = *specified.iteration_start;
        timing.direction = match specified.playback_direction {
            PlaybackDirection::Normal => AnimationDirection::Normal,
            PlaybackDirection::Reverse => AnimationDirection::Reverse,
            PlaybackDirection::Alternate => AnimationDirection::Alternate,
            PlaybackDirection::Alternate_reverse => AnimationDirection::AlternateReverse,
        };
        timing.fill_mode = match specified.fill_mode {
            FillMode::None | FillMode::Auto => AnimationFillMode::None,
            FillMode::Forwards => AnimationFillMode::Forwards,
            FillMode::Backwards => AnimationFillMode::Backwards,
            FillMode::Both => AnimationFillMode::Both,
        };
        timing.easing = specified.easing_function.to_computed_value_without_context();
        timing.set_given(GivenTimes {
            delay: *specified.start_delay / 1000.,
            end_delay: *specified.end_delay / 1000.,
            duration: match specified.iteration_duration {
                IterationDurationOrAuto::Duration(duration) => Some(duration / 1000.),
                IterationDurationOrAuto::Auto => None,
            },
        });
    }

    /// Takes the timing properties over from the style threads.
    pub(crate) fn read_timing(&self, timing: &ScriptedTiming) {
        let milliseconds = |seconds: f64| Finite::new(seconds * 1000.).unwrap_or_default();
        *self.specified_timing_properties.borrow_mut() = SpecifiedTimingProperties {
            start_delay: milliseconds(timing.given.delay),
            end_delay: milliseconds(timing.given.end_delay),
            fill_mode: match timing.fill_mode {
                AnimationFillMode::None => FillMode::None,
                AnimationFillMode::Forwards => FillMode::Forwards,
                AnimationFillMode::Backwards => FillMode::Backwards,
                AnimationFillMode::Both => FillMode::Both,
            },
            iteration_count: timing.iterations,
            iteration_start: Finite::new(timing.iteration_start).unwrap_or_default(),
            iteration_duration: match timing.given.duration {
                Some(duration) => IterationDurationOrAuto::Duration(duration * 1000.),
                None => IterationDurationOrAuto::Auto,
            },
            playback_direction: match timing.direction {
                AnimationDirection::Normal => PlaybackDirection::Normal,
                AnimationDirection::Reverse => PlaybackDirection::Reverse,
                AnimationDirection::Alternate => PlaybackDirection::Alternate,
                AnimationDirection::AlternateReverse => PlaybackDirection::Alternate_reverse,
            },
            easing_function: TimingFunction::from_computed_value(&timing.easing),
        };
    }

    /// The styles may have changed the timing since the script asked.
    fn follow_style(&self, cx: &mut JSContext) {
        if let Some(animation) = self.animation.get() &&
            animation.id_in_style().is_some()
        {
            animation.update_styles(cx);
            let timing = animation.timing().read().clone();
            self.read_timing(&timing);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#update-the-timing-properties-of-an-animation-effect>
    pub(crate) fn update_the_timing_properties(
        &self,
        cx: &mut JSContext,
        input: &OptionalEffectTiming,
    ) -> Fallible<()> {
        // Step 1. If the iterationStart member of input exists and is less than zero,
        // throw a TypeError and abort this procedure.
        if input
            .iterationStart
            .is_some_and(|iteration_start| *iteration_start < 0.0)
        {
            return Err(Error::Type(
                c"Negative values for iterationStart are not allowed".to_owned(),
            ));
        }

        // Step 2. If the iterations member of input exists, and is less than zero or is the value NaN,
        // throw a TypeError and abort this procedure.
        if input
            .iterations
            .is_some_and(|iterations| iterations < 0.0 || iterations.is_nan())
        {
            return Err(Error::Type(
                c"\"iterations\" must be a positive number".to_owned(),
            ));
        }

        // Step 3. If the duration member of input exists, and is less than zero, is the value NaN,
        // or is a string other than the lowercase auto, throw a TypeError and abort this procedure.
        let Ok(duration) = input
            .duration
            .as_ref()
            .map(|duration| match duration {
                UnrestrictedDoubleOrString::UnrestrictedDouble(double) => {
                    if *double < 0.0 || double.is_nan() {
                        Err(())
                    } else {
                        Ok(IterationDurationOrAuto::Duration(*double))
                    }
                },
                UnrestrictedDoubleOrString::String(string) => {
                    if string == "auto" {
                        Ok(IterationDurationOrAuto::Auto)
                    } else {
                        Err(())
                    }
                },
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"duration\" must be a positive number".to_owned(),
            ));
        };

        // Step 4. If the easing member of input exists but cannot be parsed using the <easing-function> production [CSS-EASING-1],
        // throw a TypeError and abort this procedure.
        let Ok(easing) = input
            .easing
            .as_ref()
            .map(|easing| {
                let easing = easing.str();
                let mut parser = Parser::new(&easing);

                // None of these values should matter
                let document = self.window.Document();
                let urlextradata = document.url().into_url().into();
                let parser_context = parser_context_for_document(
                    &document,
                    CssRuleType::Style,
                    ParsingMode::DEFAULT,
                    &urlextradata,
                );
                TimingFunction::parse(&parser_context, &mut parser).map_err(|_| ())
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"easing\" is not a valid timing function".to_owned(),
            ));
        };

        self.follow_style(cx);

        // Step 5. Assign each member that exists in input to the corresponding timing property of effect as follows:
        // delay → start delay
        let mut specified_timing_properties = self.specified_timing_properties.borrow_mut();
        if let Some(start_delay) = input.delay {
            specified_timing_properties.start_delay = start_delay;
        }

        // endDelay → end delay
        if let Some(end_delay) = input.endDelay {
            specified_timing_properties.end_delay = end_delay;
        }

        // fill → fill mode
        if let Some(fill) = input.fill {
            specified_timing_properties.fill_mode = fill;
        }

        // iterationStart → iteration start
        if let Some(iteration_start) = input.iterationStart {
            specified_timing_properties.iteration_start = iteration_start;
        }

        // iterations → iteration count
        if let Some(iterations) = input.iterations {
            specified_timing_properties.iteration_count = iterations;
        }

        // duration → iteration duration
        if let Some(duration) = duration {
            specified_timing_properties.iteration_duration = duration;
        }

        // direction → playback direction
        if let Some(direction) = input.direction {
            specified_timing_properties.playback_direction = direction;
        }

        // easing → easing function
        if let Some(easing) = easing {
            specified_timing_properties.easing_function = easing;
        }
        Ok(())
    }
}

impl AnimationEffectMethods<crate::DomTypeHolder> for AnimationEffect {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-gettiming>
    fn GetTiming(&self, cx: &mut JSContext) -> EffectTiming<crate::DomTypeHolder> {
        // > Returns the specified timing properties for this animation effect.
        self.follow_style(cx);
        let specified_timing_properties = self.specified_timing_properties.borrow();
        EffectTiming {
            delay: specified_timing_properties.start_delay,
            direction: specified_timing_properties.playback_direction,
            duration: specified_timing_properties.iteration_duration.into(),
            easing: specified_timing_properties
                .easing_function
                .to_css_string()
                .into(),
            endDelay: specified_timing_properties.end_delay,
            fill: specified_timing_properties.fill_mode,
            iterationStart: specified_timing_properties.iteration_start,
            iterations: specified_timing_properties.iteration_count,
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-getcomputedtiming>
    fn GetComputedTiming(
        &self,
        cx: &mut JSContext,
    ) -> ComputedEffectTiming<crate::DomTypeHolder> {
        // > Returns the calculated timing properties for this animation effect.
        self.follow_style(cx);
        let specified_timing_properties = self.specified_timing_properties.borrow().clone();

        // > while getTiming() can return the string auto, getComputedTiming() must return a number
        // > corresponding to the calculated value of the iteration duration as defined in the description
        // > of the duration member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by zero.
        //
        // That is done below. All times are percentages if the animation follows scrolling.

        // > likewise, while getTiming() can return the string auto, getComputedTiming() must return the
        // > specific FillMode used for timing calculations as defined in the description of the fill
        // > member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by the none FillMode.
        let computed_fill_mode = if specified_timing_properties.fill_mode == FillMode::Auto {
            FillMode::None
        } else {
            specified_timing_properties.fill_mode
        };

        let mut timing = ScriptedTiming::idle();
        let mut now = 0.;
        if let Some(animation) = self.animation.get() {
            timing = animation.timing().read().clone();
            now = animation.now();
        }
        self.write_timing(&mut timing);
        self.write_timing(&mut timing);
        let (local_time, progress) = (timing.current_time(now), timing.progress(now));
        let follows_progress = timing.follows_progress();
        let mut in_percent =
            |time: f64| CSSUnitValue::new(cx, &*self.window, None, time, "percent");
        let mut time = |time: f64| {
            if follows_progress {
                UnrestrictedDoubleOrCSSNumericValue::CSSNumericValue(DomRoot::upcast(in_percent(time)))
            } else {
                UnrestrictedDoubleOrCSSNumericValue::UnrestrictedDouble(time * 1000.)
            }
        };
        let end_time = time(timing.end_time());
        let active_duration = time(timing.active_duration());
        let local_time = local_time.map(&mut time);
        let computed_duration = match time(timing.duration) {
            UnrestrictedDoubleOrCSSNumericValue::CSSNumericValue(value) => {
                Duration::CSSNumericValue(value)
            },
            UnrestrictedDoubleOrCSSNumericValue::UnrestrictedDouble(time) => {
                Duration::UnrestrictedDouble(time)
            },
        };

        ComputedEffectTiming {
            parent: EffectTiming {
                delay: specified_timing_properties.start_delay,
                direction: specified_timing_properties.playback_direction,
                duration: computed_duration,
                easing: specified_timing_properties
                    .easing_function
                    .to_css_string()
                    .into(),
                endDelay: specified_timing_properties.end_delay,
                fill: computed_fill_mode,
                iterationStart: specified_timing_properties.iteration_start,
                iterations: specified_timing_properties.iteration_count,
            },
            endTime: Some(end_time),
            activeDuration: Some(active_duration),
            localTime: Some(local_time),
            progress: Some(progress.and_then(|(progress, _)| Finite::new(progress))),
            currentIteration: Some(progress.map(|(_, iteration)| iteration)),
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-updatetiming>
    fn UpdateTiming(&self, cx: &mut JSContext, timing: &OptionalEffectTiming) -> Fallible<()> {
        // > Updates the specified timing properties of this animation effect by performing the procedure
        // > to update the timing properties of an animation effect passing the timing parameter as input.
        // An animation that follows scrolling has to have an end.
        let is_endless = timing.iterations.is_some_and(f64::is_infinite) ||
            matches!(timing.duration, Some(UnrestrictedDoubleOrString::UnrestrictedDouble(time)) if time.is_infinite());
        if is_endless &&
            self.animation.get().is_some_and(|animation| {
                animation.timing().read().follows_progress()
            })
        {
            return Err(Error::Type(c"The effect has to have an end".to_owned()));
        }
        self.update_the_timing_properties(cx, timing)?;
        if let Some(animation) = self.animation.get() {
            let is_set = [
                (timing.duration.is_some(), SetByScript::DURATION),
                (timing.delay.is_some(), SetByScript::DELAY),
                (timing.iterations.is_some(), SetByScript::ITERATIONS),
                (timing.direction.is_some(), SetByScript::DIRECTION),
                (timing.fill.is_some(), SetByScript::FILL_MODE),
            ];
            for (_, what) in is_set.into_iter().filter(|(is_set, _)| *is_set) {
                animation.set_by_script(what);
            }
            animation.effect_changed(cx, false);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf)]
enum IterationDurationOrAuto {
    Duration(f64),
    Auto,
}

impl From<IterationDurationOrAuto> for Duration {
    fn from(value: IterationDurationOrAuto) -> Self {
        match value {
            IterationDurationOrAuto::Auto => {
                Duration::String(DOMString::from_static("auto"))
            },
            IterationDurationOrAuto::Duration(double) => {
                Duration::UnrestrictedDouble(double)
            },
        }
    }
}
