/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: animations that scripts start, which Servo only has as a sketch.
//!
//! The style threads read the timing of an animation directly (`scripted_animation.rs` in Stylo).
//! The [`AnimationManager`] starts it at the next frame and notices when it ends.
//!
//! [`AnimationManager`]: crate::dom::document::animation_manager::AnimationManager

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use app_units::Au;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use js::conversions::{ConversionResult, FromJSValConvertible, ToJSValConvertible};
use js::rust::{HandleObject, HandleValue, MutableHandleValue};
use layout_api::QueryMsg;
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
use style::animation::ProgressStyle;
use style::servo::scripted_animation::{SetByScript, 
    GivenTimes, ScriptedAnimation, ScriptedTiming, SharedTiming, TimelineTime,
};
use style::stylesheets::CssRuleType;
use style::values::computed::animation::{
    AnimationRangeEnd, AnimationRangeStart, AnimationTimeline as ComputedTimeline,
};
use style::values::computed::{Context, LengthPercentage, ToComputedValue};
use style::values::generics::animation::{
    AnimationRangeValue, GenericAnimationRangeEnd, GenericAnimationRangeStart,
};
use style::values::specified::LengthPercentage as SpecifiedLengthPercentage;
use style::values::specified::animation::{TimelineRangeName, parse_animation_range};
use style_traits::{ParsingMode, ToCss};
use stylo_atoms::Atom;

use crate::css::css::parser_context_for_document;
use crate::dom::animationeffect::AnimationEffect;
use crate::dom::animationplaybackevent::AnimationPlaybackEvent;
use crate::dom::animationtimeline::percent;
use crate::dom::bindings::codegen::Bindings::AnimationBinding::{
    AnimationMethods, AnimationPlayState, AnimationReplaceState, TimelineRangeOffset,
};
use crate::dom::bindings::codegen::Bindings::AnimationPlaybackEventBinding::AnimationPlaybackEventInit;
use crate::dom::bindings::codegen::Bindings::CSSStyleValueBinding::CSSStyleValueMethods;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue;
use crate::dom::bindings::conversions::{StringificationBehavior, root_from_handleobject};
use crate::dom::bindings::root::{Dom, MutNullableDom};
use crate::dom::bindings::trace::RootedTraceableBox;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::document::RenderingUpdateReason;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::progress::{ProgressGeometry, ProgressResolver};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::scrolltimeline::ScrollTimeline;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::types::{AnimationTimeline, CSSAnimation, CSSTransition, KeyframeEffect};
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

    /// For an animation or a transition of a stylesheet, what it is called in the style threads.
    /// They have it until its element loses it.
    id_in_style: Option<u64>,

    /// Whether such an animation has got other keyframes than those of its stylesheet.
    has_other_keyframes: Cell<bool>,

    /// Whether a change of the styles has cancelled it, and promises have to be rejected.
    is_cancelled_by_style: Cell<bool>,

    /// Whether a script has given it a timeline. `timeline` is made from the styles otherwise, if
    /// it comes from a stylesheet.
    has_other_timeline: Cell<bool>,

    /// The part of a timeline that follows scrolling in which it runs, if a script has set it.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    range: RefCell<(Option<AnimationRangeStart>, Option<AnimationRangeEnd>)>,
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
        let timing = Arc::new(RwLock::new(ScriptedTiming::idle()));
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self::new_inherited(window, timing, None)),
            window,
            proto,
        )
    }

    pub(crate) fn new_inherited(
        window: &Window,
        timing: SharedTiming,
        id_in_style: Option<u64>,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            event_target: EventTarget::new_inherited(),
            window: Dom::from_ref(window),
            timeline: Default::default(),
            associated_effect: Default::default(),
            id: Default::default(),
            number: NEXT.fetch_add(1, Ordering::Relaxed),
            timing,
            ready: Default::default(),
            finished: Default::default(),
            is_end_known: Cell::new(false),
            id_in_style,
            has_other_keyframes: Cell::new(false),
            is_cancelled_by_style: Cell::new(false),
            has_other_timeline: Cell::new(false),
            range: Default::default(),
        }
    }

    /// The object for an animation or a transition of a stylesheet.
    pub(crate) fn of_stylesheet(
        cx: &mut JSContext,
        window: &Window,
        effect: &KeyframeEffect,
        id: u64,
        name: DOMString,
        is_transition: bool,
        timing: SharedTiming,
    ) -> DomRoot<Self> {
        let animation: DomRoot<Self> = if is_transition {
            DomRoot::upcast(CSSTransition::new(cx, window, name, timing, id))
        } else {
            DomRoot::upcast(CSSAnimation::new(cx, window, name, timing, id))
        };
        let document = window.document_unrooted(cx.no_gc());
        animation.timeline.set(Some(document.Timeline().upcast()));
        effect.upcast::<AnimationEffect>().set_animation(Some(&animation));
        animation.associated_effect.set(Some(effect.upcast()));
        animation
    }

    /// The timeline that follows scrolling, if a script has given it one.
    pub(crate) fn scroll_timeline(&self) -> Option<DomRoot<ScrollTimeline>> {
        if self.id_in_style.is_some() && !self.has_other_timeline.get() {
            return None;
        }
        self.timeline.get().and_then(DomRoot::downcast)
    }

    /// The timeline that scripts have got for it last.
    pub(crate) fn last_timeline(&self) -> Option<DomRoot<ScrollTimeline>> {
        self.timeline.get().and_then(DomRoot::downcast)
    }

    /// Lets scripts hear of its end again, if it has been scrolled back from there.
    pub(crate) fn forget_end_if_moved_back(&self, now: f64) {
        if self.is_end_known.get() && !self.timing.read().has_ended(now) {
            self.is_end_known.set(false);
        }
    }

    /// The part of its timeline in which it runs: what scripts have set, and else what the styles
    /// say.
    pub(crate) fn range(
        &self,
        style: Option<&ProgressStyle>,
    ) -> (AnimationRangeStart, AnimationRangeEnd) {
        let (start, end) = self.range.borrow().clone();
        let start = start.or_else(|| style.map(|style| style.range_start.clone()));
        let end = end.or_else(|| style.map(|style| style.range_end.clone()));
        (
            start.unwrap_or_else(AnimationRangeStart::normal),
            end.unwrap_or_else(AnimationRangeEnd::normal),
        )
    }

    /// Looks where the timeline is if the next frame does not do that, or has not done it yet.
    fn look_at_timeline(&self, cx: &mut JSContext) {
        let is_waiting = self.is_idle() || self.timing.read().is_play_pending;
        if !is_waiting || !self.timing.read().follows_progress() {
            return;
        }
        let Some(timeline) = self.scroll_timeline() else {
            return;
        };
        let geometry = timeline.geometry(cx);
        let (start, end) = self.range(None);
        let mut timing = self.timing.write();
        match geometry {
            Some(geometry) => timing.look(
                Some(geometry.time()),
                geometry.times(&start, &end),
                geometry.is_at_edge(),
            ),
            None => {
                let range = timing.range;
                timing.look(None, range, false);
            },
        }
    }

    /// Works out where the keyframes in ranges of the timeline are, for scripts.
    pub(crate) fn place_named_keyframes(&self, cx: &mut JSContext, effect: &KeyframeEffect) {
        let geometry = self
            .scroll_timeline()
            .and_then(|timeline| timeline.geometry(cx));
        self.place_keyframes(effect, geometry.as_ref());
    }

    /// Returns whether keyframes have moved.
    pub(crate) fn place_keyframes(
        &self,
        effect: &KeyframeEffect,
        geometry: Option<&ProgressGeometry>,
    ) -> bool {
        let Some(geometry) = geometry else {
            return effect.place_named_keyframes(None);
        };
        let (start, end) = self.range(None);
        let times = geometry.times(&start, &end);
        effect.place_named_keyframes(Some(&|selector| geometry.keyframe_offset(selector, times)))
    }

    /// Lets styles that have been set take effect on an animation of a stylesheet.
    pub(crate) fn update_styles(&self, cx: &mut JSContext) {
        if self.id_in_style.is_some() {
            self.window
                .layout_reflow(cx, QueryMsg::ResolvedFontStyleQuery);
        }
    }

    /// From now on stylesheets do not change this any more.
    pub(crate) fn set_by_script(&self, what: SetByScript) {
        self.timing.write().set_by_script.insert(what);
    }

    fn kind_of(timeline: Option<&AnimationTimeline>) -> TimelineTime {
        match timeline {
            None => TimelineTime::Never,
            Some(timeline) if timeline.is::<ScrollTimeline>() => TimelineTime::Progress(None),
            Some(_) => TimelineTime::Document,
        }
    }

    /// A time of this animation, for scripts.
    fn time_for_script(
        &self,
        cx: &mut JSContext,
        seconds: Option<f64>,
    ) -> Option<DoubleOrCSSNumericValue> {
        let seconds = seconds?;
        if self.timing.read().follows_progress() {
            Some(percent(cx, &self.window, seconds))
        } else {
            milliseconds(Some(seconds)).map(DoubleOrCSSNumericValue::Double)
        }
    }

    /// <https://drafts.csswg.org/web-animations-2/#validating-a-css-numberish-time>
    fn time_from_script(&self, time: &DoubleOrCSSNumericValue) -> Fallible<f64> {
        let follows_progress = self.timing.read().follows_progress();
        let (value, unit) = match time {
            DoubleOrCSSNumericValue::Double(time) => (**time, "ms"),
            DoubleOrCSSNumericValue::CSSNumericValue(value) => value
                .as_unit_value()
                .map_or((0., ""), |value| (value.value(), value.unit())),
        };
        match unit {
            "percent" if follows_progress => Ok(value),
            "number" | "ms" if !follows_progress => Ok(value / 1000.),
            "s" if !follows_progress => Ok(value),
            _ => Err(Error::Type(c"This is not a time of this animation".to_owned())),
        }
    }

    /// What the styles say about scrolling, if they still decide.
    fn progress_style(&self) -> Option<Box<ProgressStyle>> {
        let id = self.id_in_style.filter(|_| !self.has_other_timeline.get())?;
        self.window
            .Document()
            .animation_manager()
            .progress_style(id)
    }

    /// The range that applies, from the script or from the styles.
    fn used_range(&self) -> (AnimationRangeStart, AnimationRangeEnd) {
        self.range(self.progress_style().as_deref())
    }

    fn range_for_script(
        &self,
        cx: &mut JSContext,
        value: &AnimationRangeValue<LengthPercentage>,
        mut result: MutableHandleValue,
    ) {
        if value.name == TimelineRangeName::Normal {
            DOMString::from_static("normal").to_jsval(cx, result);
            return;
        }
        let (number, unit) = match value.lp.to_percentage() {
            Some(percentage) => (percentage.0 * 100., "percent"),
            None if !value.lp.has_percentage() => {
                (value.lp.to_used_value(Au(0)).to_f32_px(), "px")
            },
            None => {
                // There is no object for sums yet.
                DOMString::from(value.lp.to_css_string()).to_jsval(cx, result);
                return;
            },
        };
        // The shortest way to write the number.
        let number = number.to_string().parse().unwrap_or(number as f64);
        let offset = CSSUnitValue::new(cx, &*self.window, None, number, unit);
        let name = match value.name {
            TimelineRangeName::None => None,
            name => Some(DOMString::from(name.to_css_string())),
        };
        let dictionary = RootedTraceableBox::new(TimelineRangeOffset {
            offset: Some(Dom::from_ref(offset.upcast())),
            rangeName: Some(name),
        });
        dictionary.to_jsval(cx, result.reborrow());
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangestart>
    fn range_from_script(
        &self,
        cx: &mut JSContext,
        value: HandleValue,
        is_start: bool,
    ) -> Fallible<AnimationRangeValue<LengthPercentage>> {
        let invalid = || Error::Type(c"Not a part of a timeline".to_owned());
        let mut text = None;
        if value.is_object() {
            rooted!(&in(cx) let object = value.to_object());
            if let Ok(value) = root_from_handleobject::<CSSStyleValue>(cx, object.handle()) {
                text = Some(value.Stringifier().to_string());
            } else {
                let offset = match TimelineRangeOffset::new(cx, value) {
                    Ok(ConversionResult::Success(offset)) => offset,
                    Ok(ConversionResult::Failure(_)) => return Err(invalid()),
                    Err(()) => return Err(Error::JSFailed),
                };
                let name = offset.rangeName.clone().flatten();
                let name = name.map_or(String::new(), |name| name.to_string());
                let place = match &offset.offset {
                    Some(offset) => offset.upcast::<CSSStyleValue>().Stringifier().to_string(),
                    None => String::new(),
                };
                text = Some(format!("{name} {place}"));
            }
        }
        let text = match text {
            Some(text) => text,
            None => match DOMString::from_jsval(cx, value, StringificationBehavior::Default) {
                Ok(ConversionResult::Success(text)) => text.to_string(),
                _ => return Err(Error::JSFailed),
            },
        };
        let document = self.window.Document();
        let url = document.url().into_url().into();
        let context =
            parser_context_for_document(&document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
        let default = if is_start {
            SpecifiedLengthPercentage::zero_percent()
        } else {
            SpecifiedLengthPercentage::hundred_percent()
        };
        let mut input = Parser::new(&text);
        let value = input
            .parse_entirely(|input| parse_animation_range(&context, input, default.clone()))
            .map_err(|_| invalid())?;
        // There is no element whose font or container such a unit could refer to.
        if matches!(&value.lp, SpecifiedLengthPercentage::Length(length)
            if !length.is_absolute())
        {
            return Err(invalid());
        }
        Ok(Context::for_media_query_evaluation(
            self.window.layout().device(),
            document.quirks_mode(),
            |context| value.to_computed_value(context),
        ))
    }

    fn range_changed(&self, cx: &mut JSContext) {
        self.look_at_timeline(cx);
        if !self.is_idle() {
            self.show(cx.no_gc(), false);
        }
    }

    pub(crate) fn id_in_style(&self) -> Option<u64> {
        self.id_in_style
    }

    pub(crate) fn has_other_keyframes(&self) -> bool {
        self.has_other_keyframes.get()
    }

    /// Brings it to its idle state after the style has lost it. Returns whether it was not idle.
    pub(crate) fn cancel_by_style(&self) -> bool {
        if self.is_idle() {
            return false;
        }
        self.make_idle();
        self.is_cancelled_by_style.set(true);
        true
    }

    fn make_idle(&self) {
        {
            let mut timing = self.timing.write();
            timing.start_time = None;
            timing.hold_time = None;
            timing.is_play_pending = false;
            timing.is_pause_pending = false;
            timing.pending_rate = None;
        }
        self.is_end_known.set(false);
    }

    /// Those that wait for this animation will not get what they wait for.
    fn reject_promises(&self, cx: &mut JSContext) {
        for place in [&self.ready, &self.finished] {
            let promise = place.borrow().as_ref().map(|promise| promise.root(cx));
            if let Some(promise) = promise.filter(|promise| promise.is_pending()) {
                promise.set_promise_is_handled(cx);
                promise.reject_error(cx, Error::Abort(None));
                *place.safe_borrow_mut(cx.no_gc()) = None;
            }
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
        if has_new_keyframes {
            self.has_other_keyframes.set(true);
        }
        let document = self.window.Document();
        document.animation_manager().add_scripted_animation(
            no_gc,
            &self.window,
            self,
            has_new_keyframes,
        );
        // Without this, nothing would start one that changes no picture.
        document.add_rendering_update_reason(RenderingUpdateReason::AnimationsChanged);
    }

    /// What the style threads need to know, if there is an effect on an element.
    pub(crate) fn for_style(&self) -> Option<ScriptedAnimation> {
        let effect = self.keyframe_effect()?;
        let document = self.window.Document();
        Some(ScriptedAnimation::new(
            self.number,
            Arc::new(effect.keyframes_for_style(&document)),
            effect.composition(),
            effect.iterations_accumulate(),
            self.timing.clone(),
        ))
    }

    /// The timing or the keyframes of the effect are different now.
    pub(crate) fn effect_changed(&self, cx: &mut JSContext, has_new_keyframes: bool) {
        match self.associated_effect.get() {
            Some(effect) => effect.write_timing(&mut self.timing.write()),
            None => self.timing.write().set_given(GivenTimes {
                duration: Some(0.),
                ..GivenTimes::default()
            }),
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
        // Scrolling starts those that follow it.
        if !timing.is_play_pending || timing.timeline != TimelineTime::Document {
            return false;
        }
        timing.start(now);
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
        if self.is_cancelled_by_style.replace(false) {
            self.reject_promises(cx);
        }
        self.fire(cx, "cancel", false);
    }

    fn fire(&self, cx: &mut JSContext, name: &str, has_time: bool) {
        let now = self.now();
        let current_time = has_time
            .then(|| self.current_time_in_seconds(now))
            .flatten();
        let timeline_time = self.timing.read().timeline_time(now);
        let init = RootedTraceableBox::new(AnimationPlaybackEventInit {
            parent: EventInit::empty(),
            currentTime: self.time_for_script(cx, current_time),
            timelineTime: self.time_for_script(cx, timeline_time),
        });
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
        self.look_at_timeline(cx);
        let now = self.now();
        {
            let mut timing = self.timing.write();
            let time = timing.current_time(now);
            let end = timing.end_time();
            let rate = timing.effective_rate();
            if timing.follows_progress() {
                // Where it begins depends on how far something is scrolled at the next frame.
                timing.is_aligned |= auto_rewind || time.is_none();
                if timing.hold_time.is_some() {
                    timing.start_time = None;
                }
                if timing.is_aligned && timing.has_ended(now) {
                    timing.hold_time = None;
                    timing.start_time = None;
                }
                timing.is_play_pending = true;
                timing.is_pause_pending = false;
                drop(timing);
                self.show(cx.no_gc(), false);
                return Ok(());
            }
            let was_running =
                timing.is_play_pending || timing.start_time.is_some() && timing.hold_time.is_none();
            let mut hold = None;
            if rate >= 0. {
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
                if timing.pending_rate.is_none() {
                    return Ok(());
                }
                // It goes on as before until the next frame.
            } else {
                timing.hold_time = hold.or(time);
                timing.start_time = None;
            }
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
        if let Some(timeline) = timeline {
            animation.timeline.set(timeline);
            animation.timing.write().timeline = Self::kind_of(timeline);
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
        self.set_by_script(SetByScript::EFFECT);
        self.effect_changed(cx, true);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-timeline>
    fn GetTimeline(&self, cx: &mut JSContext) -> Option<DomRoot<AnimationTimeline>> {
        if self.id_in_style.is_none() || self.has_other_timeline.get() {
            return self.timeline.get();
        }
        // The styles may have given it another one since somebody asked.
        self.window
            .layout_reflow(cx, QueryMsg::ScrollingAreaOrOffsetQuery);
        let Some(progress) = self.progress_style() else {
            let document = self.window.Document();
            self.timeline.set(Some(document.Timeline().upcast()));
            return self.timeline.get();
        };
        let effect = self.keyframe_effect()?;
        let target = effect.target()?;
        let source = ProgressResolver::new(&self.window, cx.no_gc()).resolve(
            &progress.timeline,
            &target,
            effect.pseudo_element().is_some(),
        )?;
        let is_named = matches!(progress.timeline, ComputedTimeline::Timeline(_));
        let timeline = self
            .window
            .Document()
            .animation_manager()
            .timeline_of_style(cx, &self.window, &source, self, is_named);
        self.timeline.set(Some(timeline.upcast()));
        Some(DomRoot::upcast(timeline))
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-timeline>
    fn SetTimeline(&self, cx: &mut JSContext, timeline: Option<&AnimationTimeline>) {
        if self.GetTimeline(cx).as_deref().map(std::ptr::from_ref) == timeline.map(std::ptr::from_ref)
        {
            return;
        }
        let now = self.now();
        self.timeline.set(timeline);
        self.has_other_timeline.set(true);
        self.timing
            .write()
            .set_timeline(Self::kind_of(timeline), now);
        self.window
            .Document()
            .animation_manager()
            .note_other_timeline(self);
        let has_moved_keyframes = self
            .keyframe_effect()
            .is_some_and(|effect| effect.place_named_keyframes(None));
        if !self.is_idle() {
            self.show(cx.no_gc(), has_moved_keyframes);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn GetStartTime(&self, cx: &mut JSContext) -> Option<DoubleOrCSSNumericValue> {
        self.update_styles(cx);
        let time = self.timing.read().start_time;
        self.time_for_script(cx, time)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn SetStartTime(
        &self,
        cx: &mut JSContext,
        time: Option<DoubleOrCSSNumericValue>,
    ) -> ErrorResult {
        self.update_styles(cx);
        self.look_at_timeline(cx);
        let now = self.now();
        let time = time.map(|time| self.time_from_script(&time)).transpose()?;
        {
            let mut timing = self.timing.write();
            if timing.start_time.is_some() != time.is_some() {
                timing.set_by_script.insert(SetByScript::PLAY_STATE);
            }
            timing.playback_rate = timing.effective_rate();
            timing.pending_rate = None;
            timing.hold_time = match time {
                Some(_) if timing.playback_rate != 0. => None,
                _ => timing.current_time(now),
            };
            timing.is_play_pending = false;
            timing.start_time = time;
            if timing.follows_progress() &&
                let Some(time) = timing.current_time(now) &&
                (time > timing.end_time() || time < 0.) &&
                timing.has_ended(now)
            {
                timing.hold_time = Some(time);
            }
            timing.is_pause_pending = false;
            timing.is_aligned = false;
        }
        self.tell_about_start(cx);
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn GetCurrentTime(&self, cx: &mut JSContext) -> Option<DoubleOrCSSNumericValue> {
        self.update_styles(cx);
        self.look_at_timeline(cx);
        let time = self.current_time_in_seconds(self.now());
        self.time_for_script(cx, time)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn SetCurrentTime(
        &self,
        cx: &mut JSContext,
        time: Option<DoubleOrCSSNumericValue>,
    ) -> ErrorResult {
        self.look_at_timeline(cx);
        let now = self.now();
        let Some(time) = time else {
            if self.timing.read().current_time(now).is_some() {
                return Err(Error::Type(c"The current time cannot be null".to_owned()));
            }
            return Ok(());
        };
        let time = self.time_from_script(&time)?;
        {
            let mut timing = self.timing.write();
            timing.is_aligned = false;
            let is_progress = timing.follows_progress();
            match timing.timeline_time(now) {
                Some(now)
                    if timing.start_time.is_some() &&
                        !timing.is_pause_pending &&
                        (is_progress || timing.hold_time.is_none()) &&
                        timing.playback_rate != 0. =>
                {
                    timing.start_time = Some(now - time / timing.playback_rate);
                    // Beyond its end, it stays there.
                    let is_beyond = time > timing.end_time() || time < 0.;
                    timing.hold_time = Some(time)
                        .filter(|_| is_progress && is_beyond && timing.has_ended(now));
                },
                _ => {
                    timing.hold_time = Some(time);
                    if is_progress {
                        timing.start_time = None;
                    }
                },
            }
            if is_progress && std::mem::take(&mut timing.is_pause_pending) {
                timing.is_play_pending = false;
                timing.playback_rate = timing.effective_rate();
                timing.pending_rate = None;
            }
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-2/#dom-animation-overallprogress>
    fn GetOverallProgress(&self) -> Option<Finite<f64>> {
        let time = self.current_time_in_seconds(self.now())?;
        let end = self.timing.read().end_time();
        Finite::new(if end == 0. {
            if time < 0. { 0. } else { 1. }
        } else if end.is_infinite() {
            0.
        } else {
            (time / end).clamp(0., 1.)
        })
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangestart>
    fn RangeStart(&self, cx: &mut JSContext, result: MutableHandleValue) {
        self.range_for_script(cx, &self.used_range().0.0, result);
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangestart>
    fn SetRangeStart(&self, cx: &mut JSContext, value: HandleValue) -> ErrorResult {
        let start = self.range_from_script(cx, value, true)?;
        self.range.borrow_mut().0 = Some(GenericAnimationRangeStart(start));
        self.range_changed(cx);
        Ok(())
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangeend>
    fn RangeEnd(&self, cx: &mut JSContext, result: MutableHandleValue) {
        self.range_for_script(cx, &self.used_range().1.0, result);
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-animation-rangeend>
    fn SetRangeEnd(&self, cx: &mut JSContext, value: HandleValue) -> ErrorResult {
        let end = self.range_from_script(cx, value, false)?;
        self.range.borrow_mut().1 = Some(GenericAnimationRangeEnd(end));
        self.range_changed(cx);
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
            let old_rate = std::mem::replace(&mut timing.playback_rate, *rate);
            timing.pending_rate = None;
            if timing.follows_progress() {
                // It begins at the other end if it runs backwards.
                if (old_rate < 0.) != (*rate < 0.) &&
                    let Some(start) = timing.start_time
                {
                    timing.start_time = Some(timing.range.0 + timing.range.1 - start);
                }
            } else if timing.start_time.is_some() &&
                let Some(time) = time
            {
                if *rate == 0. {
                    timing.hold_time = Some(time);
                } else if let Some(now) = timing.timeline_time(now) {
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
    fn PlayState(&self, cx: &mut JSContext) -> AnimationPlayState {
        self.update_styles(cx);
        let now = self.now();
        let is_idle = self.is_idle();
        let timing = self.timing.read();
        if timing.is_pause_pending {
            AnimationPlayState::Paused
        } else if is_idle {
            AnimationPlayState::Idle
        } else if timing.has_ended(now) && timing.is_play_pending {
            AnimationPlayState::Finished
        } else if timing.is_play_pending {
            AnimationPlayState::Running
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
    fn Pending(&self, cx: &mut JSContext) -> bool {
        self.update_styles(cx);
        self.timing.read().is_play_pending
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        self.update_styles(cx);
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
        self.make_idle();
        self.reject_promises(cx);
        let document = self.window.Document();
        document
            .animation_manager()
            .cancel_scripted_animation(cx.no_gc(), &self.window, self);
        document.add_rendering_update_reason(RenderingUpdateReason::AnimationsChanged);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finish>
    fn Finish(&self, cx: &mut JSContext) -> ErrorResult {
        self.look_at_timeline(cx);
        let now = self.now();
        {
            let mut timing = self.timing.write();
            let end = timing.end_time();
            let rate = timing.effective_rate();
            if rate == 0. || rate > 0. && end.is_infinite() {
                return Err(Error::InvalidState(None));
            }
            let limit = if rate > 0. { end } else { 0. };
            timing.playback_rate = rate;
            timing.pending_rate = None;
            timing.is_pause_pending = false;
            timing.is_aligned = false;
            // Only once its timeline says where it is can it start.
            timing.is_play_pending &=
                timing.follows_progress() && timing.timeline_time(now).is_none();
            if let Some(time) = timing.timeline_time(now) {
                timing.hold_time = None;
                timing.start_time = Some(time - limit / rate);
                // Rounding must not leave it just before its end.
                if !timing.has_ended(now) {
                    timing.start_time = Some(time - limit / rate - 1e-6);
                }
            } else {
                timing.hold_time = Some(limit);
            }
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-play>
    fn Play(&self, cx: &mut JSContext) -> ErrorResult {
        self.update_styles(cx);
        self.play(cx, true)?;
        self.set_by_script(SetByScript::PLAY_STATE);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pause>
    fn Pause(&self, cx: &mut JSContext) {
        self.update_styles(cx);
        self.set_by_script(SetByScript::PLAY_STATE);
        let time = self.current_time_in_seconds(self.now());
        if self.timing.read().follows_progress() {
            let mut timing = self.timing.write();
            if timing.timeline_time(self.now()).is_none() && timing.hold_time.is_some() {
                timing.start_time = None;
            }
            let is_nowhere = timing.start_time.is_none() && timing.hold_time.is_none();
            if timing.hold_time.is_some() && !timing.is_play_pending {
                return;
            }
            timing.is_aligned |= is_nowhere;
            timing.is_play_pending = true;
            timing.is_pause_pending = true;
            drop(timing);
            self.show(cx.no_gc(), false);
            return;
        }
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
    fn UpdatePlaybackRate(&self, cx: &mut JSContext, rate: Finite<f64>) -> ErrorResult {
        self.look_at_timeline(cx);
        let state = self.PlayState(cx);
        let now = self.now();
        {
            let mut timing = self.timing.write();
            timing.pending_rate = Some(*rate);
            if timing.is_play_pending {
                return Ok(());
            }
            match state {
                AnimationPlayState::Idle | AnimationPlayState::Paused => {
                    timing.playback_rate = *rate;
                    timing.pending_rate = None;
                    return Ok(());
                },
                AnimationPlayState::Finished => {
                    let time = match (timing.timeline_time(now), timing.start_time) {
                        (Some(now), Some(start)) => Some((now - start) * timing.playback_rate),
                        _ => None,
                    };
                    timing.playback_rate = *rate;
                    timing.pending_rate = None;
                    timing.hold_time = None;
                    timing.start_time = match (timing.timeline_time(now), time) {
                        (Some(now), _) if *rate == 0. => Some(now),
                        (Some(now), Some(time)) => Some(now - time / *rate),
                        _ => None,
                    };
                    if *rate == 0. {
                        timing.hold_time = time;
                    }
                },
                AnimationPlayState::Running => {
                    drop(timing);
                    return self.play(cx, false);
                },
            }
        }
        self.show(cx.no_gc(), false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-reverse>
    fn Reverse(&self, cx: &mut JSContext) -> ErrorResult {
        self.update_styles(cx);
        self.look_at_timeline(cx);
        let now = self.now();
        let was_paused = self.timing.read().is_paused();
        let old = {
            let mut timing = self.timing.write();
            if timing.timeline_time(now).is_none() {
                return Err(Error::InvalidState(None));
            }
            let rate = timing.effective_rate();
            // Not the negative zero, which scripts can tell from the other.
            let other = if rate == 0. { 0. } else { -rate };
            timing.pending_rate.replace(other)
        };
        let result = self.play(cx, true);
        if result.is_err() {
            self.timing.write().pending_rate = old;
        } else if was_paused {
            self.set_by_script(SetByScript::PLAY_STATE);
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
