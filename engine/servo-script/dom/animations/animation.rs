/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: animations that scripts start, which Servo only has as a sketch.
//!
//! The style threads read the timing of an animation directly (`scripted_animation.rs` in Stylo).
//! The [`AnimationManager`] starts it at the next frame and notices when it ends.
//!
//! [`AnimationManager`]: crate::dom::document::animation_manager::AnimationManager

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use parking_lot::RwLock;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::domstring::TracedDOMString;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::reflector::{DomObject, reflect_dom_object_with_proto};
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::computed_values::animation_direction::single_value::T as AnimationDirection;
use style::computed_values::animation_fill_mode::single_value::T as AnimationFillMode;
use style::servo::scripted_animation::{ScriptedAnimation, ScriptedTiming, SharedTiming};
use style::values::computed::TimingFunction;
use style::values::generics::easing::TimingKeyword;
use stylo_atoms::Atom;

use crate::dom::animationeffect::AnimationEffect;
use crate::dom::animationplaybackevent::AnimationPlaybackEvent;
use crate::dom::bindings::codegen::Bindings::AnimationBinding::{
    AnimationMethods, AnimationPlayState, AnimationReplaceState,
};
use crate::dom::bindings::codegen::Bindings::AnimationPlaybackEventBinding::AnimationPlaybackEventInit;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
use crate::dom::bindings::root::{Dom, MutNullableDom};
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::types::{AnimationTimeline, KeyframeEffect};
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#animation>
#[dom_struct]
pub(crate) struct Animation {
    event_target: EventTarget,

    window: Dom<Window>,

    /// <https://drafts.csswg.org/web-animations-1/#timeline>
    timeline: MutNullableDom<AnimationTimeline>,

    /// <https://drafts.csswg.org/web-animations-1/#animation-associated-effect>
    associated_effect: MutNullableDom<AnimationEffect>,

    id: DomRefCell<TracedDOMString>,

    /// Tells this animation from others in the style threads.
    number: u64,

    /// Where the animation is.
    #[no_trace]
    #[ignore_malloc_size_of = "Arc"]
    timing: SharedTiming,

    /// <https://drafts.csswg.org/web-animations-1/#current-ready-promise>
    ready: DomRefCell<Option<TracedPromise>>,

    /// <https://drafts.csswg.org/web-animations-1/#current-finished-promise>
    finished: DomRefCell<Option<TracedPromise>>,

    /// Whether scripts have been told, or are about to be, that the animation has ended.
    is_end_known: Cell<bool>,
}

fn milliseconds(seconds: Option<f64>) -> Option<Finite<f64>> {
    Finite::new(seconds? * 1000.)
}

impl Animation {
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event_target: EventTarget::new_inherited(),
                window: Dom::from_ref(window),
                timeline: Default::default(),
                associated_effect: Default::default(),
                id: Default::default(),
                number: NEXT.fetch_add(1, Ordering::Relaxed),
                timing: Arc::new(RwLock::new(Self::idle_timing())),
                ready: Default::default(),
                finished: Default::default(),
                is_end_known: Cell::new(false),
            }),
            window,
            proto,
        )
    }

    pub(crate) fn idle_timing() -> ScriptedTiming {
        ScriptedTiming {
            start_time: None,
            hold_time: None,
            playback_rate: 1.,
            is_play_pending: false,
            delay: 0.,
            end_delay: 0.,
            duration: 0.,
            iterations: 1.,
            iteration_start: 0.,
            direction: AnimationDirection::Normal,
            fill_mode: AnimationFillMode::None,
            easing: TimingFunction::Keyword(TimingKeyword::Linear),
        }
    }

    pub(crate) fn timing(&self) -> &SharedTiming {
        &self.timing
    }

    pub(crate) fn number(&self) -> u64 {
        self.number
    }

    /// The time of the page's animations, in seconds.
    pub(crate) fn now(&self) -> f64 {
        self.window.Document().current_animation_timeline_value()
    }

    pub(crate) fn keyframe_effect(&self) -> Option<DomRoot<KeyframeEffect>> {
        self.associated_effect
            .get()
            .and_then(DomRoot::downcast::<KeyframeEffect>)
    }

    /// Tells the style threads and the animation manager about this animation, after something
    /// about it has changed.
    fn show(&self, no_gc: &NoGC, has_new_keyframes: bool) {
        if !self.timing.read().has_ended(self.now()) {
            self.is_end_known.set(false);
        }
        self.window
            .Document()
            .animation_manager()
            .add_scripted_animation(no_gc, &self.window, self, has_new_keyframes);
    }

    /// What the style threads need to know, if there is an effect on an element.
    pub(crate) fn for_style(&self) -> Option<ScriptedAnimation> {
        let effect = self.keyframe_effect()?;
        let document = self.window.Document();
        Some(ScriptedAnimation::new(
            self.number,
            Arc::new(effect.keyframes_for_style(&document)),
            effect.composition(),
            self.timing.clone(),
        ))
    }

    /// The timing or the keyframes of the effect are different now.
    pub(crate) fn effect_changed(&self, cx: &mut JSContext, has_new_keyframes: bool) {
        match self.associated_effect.get() {
            Some(effect) => effect.write_timing(&mut self.timing.write()),
            None => {
                let mut timing = self.timing.write();
                (timing.duration, timing.delay, timing.end_delay) = (0., 0., 0.);
            },
        }
        if !self.is_idle() {
            self.show(cx.no_gc(), has_new_keyframes);
        }
    }

    fn is_idle(&self) -> bool {
        let timing = self.timing.read();
        timing.start_time.is_none() && timing.hold_time.is_none() && !timing.is_play_pending
    }

    /// Starts the animation if it waits for the next frame. Returns whether it did.
    pub(crate) fn start_if_pending(&self, now: f64) -> bool {
        let mut timing = self.timing.write();
        if !timing.is_play_pending {
            return false;
        }
        timing.is_play_pending = false;
        if timing.playback_rate == 0. {
            timing.start_time = Some(now);
        } else {
            let hold = timing.hold_time.take().unwrap_or_default();
            timing.start_time = Some(now - hold / timing.playback_rate);
        }
        true
    }

    /// Whether the animation has ended and scripts do not know it yet. They count as told after
    /// this.
    pub(crate) fn has_newly_ended(&self, now: f64) -> bool {
        self.timing.read().has_ended(now) && !self.is_end_known.replace(true)
    }

    /// <https://drafts.csswg.org/web-animations-1/#update-an-animations-finished-state>
    pub(crate) fn tell_about_end(&self, cx: &mut JSContext) {
        // A handler that was called just before may have started it again.
        if !self.is_end_known.get() {
            return;
        }
        let finished = self.finished.borrow().as_ref().map(|promise| promise.root(cx));
        if let Some(promise) = finished {
            promise.resolve_native(cx, &DomRoot::from_ref(self));
        }
        self.fire(cx, "finish", true);
    }

    pub(crate) fn tell_about_start(&self, cx: &mut JSContext) {
        let ready = self.ready.borrow().as_ref().map(|promise| promise.root(cx));
        if let Some(promise) = ready {
            promise.resolve_native(cx, &DomRoot::from_ref(self));
        }
    }

    pub(crate) fn tell_about_cancel(&self, cx: &mut JSContext) {
        self.fire(cx, "cancel", false);
    }

    fn fire(&self, cx: &mut JSContext, name: &str, has_time: bool) {
        let now = self.now();
        let current_time = has_time
            .then(|| milliseconds(self.current_time_in_seconds(now)))
            .flatten();
        let init = AnimationPlaybackEventInit {
            parent: EventInit::empty(),
            currentTime: current_time,
            timelineTime: milliseconds(Some(now)),
        };
        let window = DomRoot::from_ref(&*self.window);
        AnimationPlaybackEvent::new(cx, &window, None, Atom::from(name), &init)
            .upcast::<Event>()
            .fire(cx, self.upcast());
    }

    /// The current time, which stops at the ends of the effect.
    fn current_time_in_seconds(&self, now: f64) -> Option<f64> {
        let timing = self.timing.read();
        let time = timing.current_time(now)?;
        if timing.hold_time.is_some() {
            Some(time)
        } else if timing.playback_rate > 0. {
            Some(time.min(timing.end_time()))
        } else {
            Some(time.max(0.))
        }
    }

    /// The promise in the given place, made when it is asked for. It is fulfilled if the
    /// animation is already where it promises.
    fn promise(
        &self,
        cx: &mut JSContext,
        place: &DomRefCell<Option<TracedPromise>>,
        is_reached: bool,
    ) -> RootedPromise {
        let known = place.borrow().as_ref().map(|promise| promise.root(cx));
        if let Some(promise) = known &&
            (is_reached || promise.is_pending())
        {
            return promise;
        }
        let promise = Promise::new(cx, &self.window.upcast());
        if is_reached {
            promise.resolve_native(cx, &DomRoot::from_ref(self));
        }
        *place.safe_borrow_mut(cx.no_gc()) = Some(promise.to_traced());
        promise
    }

    /// <https://drafts.csswg.org/web-animations-1/#playing-an-animation-section>
    fn play(&self, cx: &mut JSContext, auto_rewind: bool) -> ErrorResult {
        let now = self.now();
        {
            let mut timing = self.timing.write();
            let time = timing.current_time(now);
            let end = timing.end_time();
            let was_running =
                timing.is_play_pending || timing.start_time.is_some() && timing.hold_time.is_none();
            let mut hold = None;
            if timing.playback_rate >= 0. {
                if time.is_none_or(|time| auto_rewind && (time < 0. || time >= end)) {
                    hold = Some(0.);
                }
            } else if time.is_none_or(|time| auto_rewind && (time <= 0. || time > end)) {
                if end.is_infinite() {
                    return Err(Error::InvalidState(None));
                }
                hold = Some(end);
            }
            if hold.is_none() && was_running {
                return Ok(());
            }
            timing.hold_time = hold.or(time);
            timing.start_time = None;
            timing.is_play_pending = true;
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }
}

impl AnimationMethods<crate::DomTypeHolder> for Animation {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        effect: Option<&AnimationEffect>,
        timeline: Option<Option<&AnimationTimeline>>,
    ) -> DomRoot<Self> {
        // Step 1. Let animation be a new Animation object.
        let animation = Animation::new_with_proto(cx, window, proto);

        // Step 2. Run the procedure to set the timeline of an animation on animation passing timeline
        // as the new timeline; or, if the timeline argument is missing, passing the default document
        // timeline of the Document associated with the Window that is the current global object.
        if let Some(timeline) = timeline.flatten() {
            animation.timeline.set(Some(timeline));
        } else {
            let document = window.document_unrooted(cx.no_gc());
            let timeline = document.Timeline();
            animation.timeline.set(Some(timeline.upcast()));
        }

        // Step 3. Run the procedure to set the associated effect of an animation on animation passing
        // source as the new effect.
        animation.SetEffect(cx, effect);

        animation
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn Id(&self) -> DOMString {
        self.id.borrow().clone().root()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn SetId(&self, id: DOMString) {
        *self.id.borrow_mut() = id.traced();
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn GetEffect(&self) -> Option<DomRoot<AnimationEffect>> {
        self.associated_effect.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn SetEffect(&self, cx: &mut JSContext, effect: Option<&AnimationEffect>) {
        if let Some(old) = self.associated_effect.get() {
            if effect.is_some_and(|effect| *effect == *old) {
                return;
            }
            self.window
                .Document()
                .animation_manager()
                .remove_scripted_effect(cx.no_gc(), self);
            old.set_animation(None);
        }
        if let Some(effect) = effect {
            if let Some(other) = effect.animation() {
                other.SetEffect(cx, None);
            }
            effect.set_animation(Some(self));
        }
        self.associated_effect.set(effect);
        self.effect_changed(cx, true);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-timeline>
    fn GetTimeline(&self) -> Option<DomRoot<AnimationTimeline>> {
        self.timeline.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-timeline>
    fn SetTimeline(&self, timeline: Option<&AnimationTimeline>) {
        // All timelines are those of documents.
        self.timeline.set(timeline);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn GetStartTime(&self) -> Option<Finite<f64>> {
        milliseconds(self.timing.read().start_time)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn SetStartTime(&self, cx: &mut JSContext, time: Option<Finite<f64>>) {
        let now = self.now();
        {
            let mut timing = self.timing.write();
            timing.hold_time = match time {
                Some(_) if timing.playback_rate != 0. => None,
                _ => timing.current_time(now),
            };
            timing.start_time = time.map(|time| *time / 1000.);
            timing.is_play_pending = false;
        }
        self.tell_about_start(cx);
        self.show(cx.no_gc(), false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn GetCurrentTime(&self) -> Option<Finite<f64>> {
        milliseconds(self.current_time_in_seconds(self.now()))
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn SetCurrentTime(&self, cx: &mut JSContext, time: Option<Finite<f64>>) -> ErrorResult {
        let now = self.now();
        let Some(time) = time else {
            if self.timing.read().current_time(now).is_some() {
                return Err(Error::Type(c"The current time cannot be null".to_owned()));
            }
            return Ok(());
        };
        let time = *time / 1000.;
        {
            let mut timing = self.timing.write();
            if timing.start_time.is_some() &&
                timing.hold_time.is_none() &&
                timing.playback_rate != 0.
            {
                timing.start_time = Some(now - time / timing.playback_rate);
            } else {
                timing.hold_time = Some(time);
            }
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn PlaybackRate(&self) -> Finite<f64> {
        Finite::wrap(self.timing.read().playback_rate)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn SetPlaybackRate(&self, cx: &mut JSContext, rate: Finite<f64>) {
        let now = self.now();
        let time = self.current_time_in_seconds(now);
        {
            let mut timing = self.timing.write();
            timing.playback_rate = *rate;
            if timing.start_time.is_some() &&
                let Some(time) = time
            {
                if *rate == 0. {
                    timing.hold_time = Some(time);
                } else {
                    timing.hold_time = None;
                    timing.start_time = Some(now - time / *rate);
                }
            }
        }
        if !self.is_idle() {
            self.show(cx.no_gc(), false);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playstate>
    fn PlayState(&self) -> AnimationPlayState {
        let now = self.now();
        let timing = self.timing.read();
        if timing.is_play_pending {
            AnimationPlayState::Running
        } else if timing.current_time(now).is_none() {
            AnimationPlayState::Idle
        } else if timing.start_time.is_none() {
            AnimationPlayState::Paused
        } else if timing.has_ended(now) {
            AnimationPlayState::Finished
        } else {
            AnimationPlayState::Running
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-replacestate>
    fn ReplaceState(&self) -> AnimationReplaceState {
        AnimationReplaceState::Active
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pending>
    fn Pending(&self) -> bool {
        self.timing.read().is_play_pending
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        let is_ready = !self.timing.read().is_play_pending;
        self.promise(cx, &self.ready, is_ready)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finished>
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        let has_ended = self.is_end_known.get() && self.timing.read().has_ended(self.now());
        self.promise(cx, &self.finished, has_ended)
    }

    // <https://drafts.csswg.org/web-animations-1/#dom-animation-onfinish>
    event_handler!(finish, GetOnfinish, SetOnfinish);

    // <https://drafts.csswg.org/web-animations-1/#dom-animation-oncancel>
    event_handler!(cancel, GetOncancel, SetOncancel);

    // <https://drafts.csswg.org/web-animations-1/#dom-animation-onremove>
    event_handler!(remove, GetOnremove, SetOnremove);

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-cancel>
    fn Cancel(&self, cx: &mut JSContext) {
        if self.is_idle() {
            return;
        }
        {
            let mut timing = self.timing.write();
            timing.start_time = None;
            timing.hold_time = None;
            timing.is_play_pending = false;
        }
        self.is_end_known.set(false);
        for place in [&self.ready, &self.finished] {
            let promise = place.borrow().as_ref().map(|promise| promise.root(cx));
            if let Some(promise) = promise.filter(|promise| promise.is_pending()) {
                promise.set_promise_is_handled(cx);
                promise.reject_error(cx, Error::Abort(None));
                *place.safe_borrow_mut(cx.no_gc()) = None;
            }
        }
        self.window
            .Document()
            .animation_manager()
            .cancel_scripted_animation(cx.no_gc(), &self.window, self);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finish>
    fn Finish(&self, cx: &mut JSContext) -> ErrorResult {
        let now = self.now();
        {
            let mut timing = self.timing.write();
            let end = timing.end_time();
            let rate = timing.playback_rate;
            if rate == 0. || rate > 0. && end.is_infinite() {
                return Err(Error::InvalidState(None));
            }
            let limit = if rate > 0. { end } else { 0. };
            timing.hold_time = None;
            timing.start_time = Some(now - limit / rate);
            // Rounding must not leave it just before its end.
            if !timing.has_ended(now) {
                timing.start_time = Some(now - limit / rate - 1e-6);
            }
            timing.is_play_pending = false;
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-play>
    fn Play(&self, cx: &mut JSContext) -> ErrorResult {
        self.play(cx, true)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pause>
    fn Pause(&self, cx: &mut JSContext) {
        let time = self.current_time_in_seconds(self.now());
        {
            let mut timing = self.timing.write();
            let first = if timing.playback_rate < 0. && timing.end_time().is_finite() {
                timing.end_time()
            } else {
                0.
            };
            timing.hold_time = Some(time.unwrap_or(first));
            timing.start_time = None;
            timing.is_play_pending = false;
        }
        self.tell_about_start(cx);
        self.show(cx.no_gc(), false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-updateplaybackrate>
    fn UpdatePlaybackRate(&self, cx: &mut JSContext, rate: Finite<f64>) {
        self.SetPlaybackRate(cx, rate);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-reverse>
    fn Reverse(&self, cx: &mut JSContext) -> ErrorResult {
        let rate = self.PlaybackRate();
        self.SetPlaybackRate(cx, Finite::wrap(-*rate));
        let result = self.play(cx, true);
        if result.is_err() {
            self.SetPlaybackRate(cx, rate);
        }
        result
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-persist>
    fn Persist(&self) {
        // Animations are only replaced once they can no longer be seen.
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-commitstyles>
    fn CommitStyles(&self, cx: &mut JSContext) -> Fallible<()> {
        let Some(effect) = self.keyframe_effect() else {
            return Ok(());
        };
        let Some(element) = effect.target() else {
            return Ok(());
        };
        let style = if let Some(element) = element.downcast::<HTMLElement>() {
            element.Style(cx)
        } else if let Some(element) = element.downcast::<SVGElement>() {
            element.Style(cx)
        } else {
            return Err(Error::NoModificationAllowed(None));
        };
        let computed = self.window.GetComputedStyle(cx, &element, None);
        for name in effect.property_names() {
            let name = DOMString::from(name);
            let value = computed.GetPropertyValue(cx.no_gc(), name.clone());
            style.SetProperty(cx, name, value, DOMString::new())?;
        }
        Ok(())
    }
}
