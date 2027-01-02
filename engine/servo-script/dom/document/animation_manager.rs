/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The set of animations for a document.

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use cssparser::ToCss;
use embedder_traits::{AnimationState as AnimationsPresentState, UntrustedNodeAddress};
use js::context::NoGC;
use layout_api::AnimatingImages;
use libc::c_void;
use paint_api::ImageUpdate;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::domstring::TracedDOMString;
use script_bindings::refcounted::Trusted;
use serde::{Deserialize, Serialize};
use servo_base::id::PipelineId;
use servo_constellation_traits::ScriptToConstellationMessage;
use style::animation::{
    Animation, AnimationSetKey, AnimationState, DocumentAnimationSet, ElementAnimationSet,
    KeyframeForScript, KeyframesIterationState, ProgressStyle, ScriptAccess, Transition,
};
use style::dom::OpaqueNode;
use style::selector_parser::PseudoElement;
use style::servo::scripted_animation::SharedTiming;
use stylo_atoms::Atom;
use timers::TimerId;

use crate::dom::NodeFlags;
use crate::dom::animation::Animation as ScriptedAnimation;
use crate::dom::animationevent::AnimationEvent;
use crate::dom::bindings::codegen::Bindings::AnimationEventBinding::AnimationEventInit;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::TransitionEventBinding::TransitionEventInit;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::NoTrace;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::node::{Node, NodeDamage, NodeTraits, from_untrusted_node_address};
use crate::dom::progress::{ProgressResolver, ProgressSource};
use crate::dom::scrolltimeline::ScrollTimeline;
use crate::dom::svg::drawing_animations::DrawingAnimations;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::transitionevent::TransitionEvent;
use crate::dom::types::{CSSTransition, Document, Element, KeyframeEffect};
use crate::dom::viewtransition::transition_part_of;
use crate::dom::window::Window;
use crate::event_loop::script_thread::with_script_thread;

/// Animations and transitions that end within this many seconds are over at once while an agent
/// drives the browser. Longer ones say something, such as how long a message stays.
const LONGEST_SKIPPED: f64 = 2.0;

/// The set of animations for a document.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct AnimationManager {
    /// The map of nodes to their animation states.
    #[no_trace]
    sets: DocumentAnimationSet,

    /// The set of [`AnimatingImages`] which is used to communicate the addition
    /// and removal of animating images from layout.
    #[no_trace]
    #[conditional_malloc_size_of]
    animating_images: Arc<RwLock<AnimatingImages>>,

    /// Whether or not we have animations that are running.
    has_running_animations: Cell<bool>,

    /// Sanderling: a task will tell the painter of a change of [`Self::has_running_animations`].
    will_tell_presence: Cell<bool>,

    /// A map of nodes with in-progress CSS transitions or pending events.
    rooted_animation_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A map of nodes with in-progress image animations. This is kept outside
    /// of [`Self::animating_images`] as that data structure is shared with layout.
    rooted_image_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A list of pending animation-related events.
    pending_events: DomRefCell<Vec<TransitionOrAnimationEvent>>,

    /// The animations that scripts have started and that have not ended. Paused ones too.
    scripted: DomRefCell<Vec<Dom<ScriptedAnimation>>>,

    /// Those of them that scripts have to be told about.
    started: DomRefCell<Vec<Dom<ScriptedAnimation>>>,
    ended: DomRefCell<Vec<Dom<ScriptedAnimation>>>,
    cancelled: DomRefCell<Vec<Dom<ScriptedAnimation>>>,

    /// The animations and transitions of stylesheets that scripts have asked for, as long as
    /// their elements have them.
    of_stylesheets: DomRefCell<Vec<Dom<ScriptedAnimation>>>,

    /// The animations inside of SVG drawings.
    drawings: DrawingAnimations,

    /// The timeline value at the last time all animations were marked dirty.
    /// This is used to prevent marking animations dirty when the timeline
    /// has not changed.
    timeline_value_at_last_dirty: Cell<f64>,

    /// The [`TimerId`] of the currently scheduled animated image update callback.
    #[no_trace]
    image_callback_timer_id: Cell<Option<TimerId>>,
}

impl AnimationManager {
    pub(crate) fn new() -> Self {
        AnimationManager {
            sets: Default::default(),
            animating_images: Default::default(),
            has_running_animations: Cell::new(false),
            will_tell_presence: Cell::new(false),
            rooted_animation_nodes: Default::default(),
            rooted_image_nodes: Default::default(),
            pending_events: Default::default(),
            scripted: Default::default(),
            started: Default::default(),
            ended: Default::default(),
            cancelled: Default::default(),
            of_stylesheets: Default::default(),
            drawings: Default::default(),
            timeline_value_at_last_dirty: Cell::new(0.0),
            image_callback_timer_id: Default::default(),
        }
    }

    pub(crate) fn animating_images(&self) -> Arc<RwLock<AnimatingImages>> {
        self.animating_images.clone()
    }

    pub(crate) fn drawings(&self) -> &DrawingAnimations {
        &self.drawings
    }

    /// Moves what moves in drawings.
    pub(crate) fn update_drawings(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        now: f64,
    ) {
        if self.drawings.is_empty() {
            return;
        }
        self.drawings.update(cx, true);
        // Nothing has to be laid out if only the last frame stays.
        let is_running = self.has_running_animations(&self.sets.sets.read(), now);
        self.update_running_animations_presence(window, is_running);
    }

    fn has_running_animations(
        &self,
        sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
        now: f64,
    ) -> bool {
        sets.values().any(|state| state.needs_animation_ticks(now)) ||
            self.scripted
                .borrow()
                .iter()
                .any(|animation| animation.timing().read().is_running(now)) ||
            self.drawings.needs_ticks()
    }

    /// Lets the next frames come, because something begins to move.
    pub(crate) fn expect_running_animations(&self, window: &Window) {
        self.update_running_animations_presence(window, true);
    }

    pub(crate) fn sets(&self) -> DocumentAnimationSet {
        self.sets.clone()
    }

    pub(crate) fn clear(&self) {
        self.sets.sets.write().clear();
        self.animating_images.write().node_to_state_map.clear();
        self.rooted_animation_nodes.borrow_mut().clear();
        self.rooted_image_nodes.borrow_mut().clear();
        self.pending_events.borrow_mut().clear();
        self.drawings.clear();
        for animations in [
            &self.scripted,
            &self.started,
            &self.ended,
            &self.cancelled,
            &self.of_stylesheets,
        ] {
            animations.borrow_mut().clear();
        }
    }

    /// The animations that have an effect or will have one, on elements that fulfill a condition.
    /// Transitions come first, then animations of stylesheets, then those that scripts have started.
    ///
    /// The styles must be up to date.
    pub(crate) fn relevant_animations(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        now: f64,
        condition: impl Fn(&Element, Option<PseudoElement>) -> bool,
    ) -> Vec<DomRoot<ScriptedAnimation>> {
        self.make_animations_of_stylesheets(cx, window, &condition);
        let is_wanted = |animation: &ScriptedAnimation| {
            animation.timing().read().is_relevant(now) &&
                animation.keyframe_effect().is_some_and(|effect| {
                    effect
                        .target()
                        .is_some_and(|target| condition(&target, effect.pseudo_element()))
                })
        };

        let mut found: Vec<_> = self
            .of_stylesheets
            .borrow()
            .iter()
            .filter(|animation| is_wanted(animation))
            .map(|animation| animation.as_rooted())
            .collect();
        let places: FxHashMap<u64, usize> = {
            // Of one element, transitions are in the order in which they began, animations in that
            // of `animation-name`.
            let sets = self.sets.sets.read();
            sets.values()
                .flat_map(|set| {
                    let transitions = set.transitions.iter().map(|transition| transition.id);
                    transitions
                        .chain(set.animations.iter().map(|animation| animation.id))
                        .enumerate()
                        .map(|(place, id)| (id, place))
                })
                .collect()
        };
        let place_of_pseudo_element = |pseudo_element: Option<PseudoElement>| match pseudo_element {
            None => 0,
            Some(PseudoElement::Marker) => 1,
            Some(PseudoElement::Before) => 2,
            Some(PseudoElement::After) => 4,
            Some(PseudoElement::Backdrop) => 5,
            Some(_) => 3,
        };
        let place = |animation: &ScriptedAnimation| {
            let id = animation.id_in_style().unwrap_or_default();
            places.get(&id).copied().unwrap_or(usize::MAX)
        };
        found.sort_by(|one, other| {
            let (Some(effect), Some(other_effect)) =
                (one.keyframe_effect(), other.keyframe_effect())
            else {
                return std::cmp::Ordering::Equal;
            };
            let (Some(target), Some(other_target)) = (effect.target(), other_effect.target())
            else {
                return std::cmp::Ordering::Equal;
            };
            let order = other
                .is::<CSSTransition>()
                .cmp(&one.is::<CSSTransition>());
            let order = order.then_with(|| {
                let (node, other_node) = (target.upcast::<Node>(), other_target.upcast::<Node>());
                if *target == *other_target {
                    let place = |effect: &KeyframeEffect| {
                        effect
                            .pseudo_element()
                            .filter(PseudoElement::is_transition_part)
                            .and_then(|part| target.owner_document().place_of_transition_part(part))
                    };
                    place(&effect).cmp(&place(&other_effect))
                } else if node.is_before(cx.no_gc(), other_node) {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            });
            order
                .then_with(|| {
                    place_of_pseudo_element(effect.pseudo_element())
                        .cmp(&place_of_pseudo_element(other_effect.pseudo_element()))
                })
                .then_with(|| place(one).cmp(&place(other)))
        });

        found.extend(
            self.scripted
                .borrow()
                .iter()
                .filter(|animation| animation.id_in_style().is_none() && is_wanted(animation))
                .map(|animation| animation.as_rooted()),
        );
        found
    }

    /// The object for the animation or transition of a stylesheet that an event is about. Nothing if
    /// its element does not have it any more.
    pub(crate) fn animation_of_event(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        target: &EventTarget,
        id: u64,
    ) -> Option<DomRoot<ScriptedAnimation>> {
        self.make_animations_of_stylesheets(cx, window, |element, _| {
            std::ptr::eq(element.upcast::<EventTarget>(), target)
        });
        self.of_stylesheets
            .borrow()
            .iter()
            .find(|animation| animation.id_in_style() == Some(id))
            .map(|animation| animation.as_rooted())
    }

    /// Makes objects for the animations and transitions of stylesheets that have none yet.
    fn make_animations_of_stylesheets(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        condition: impl Fn(&Element, Option<PseudoElement>) -> bool,
    ) {
        struct Found {
            target: DomRoot<Element>,
            pseudo_element: Option<PseudoElement>,
            id: u64,
            name: DOMString,
            is_transition: bool,
            timing: SharedTiming,
            keyframes: Vec<KeyframeForScript>,
        }
        let mut all_found = Vec::new();
        {
            let rooted_nodes = self.rooted_animation_nodes.borrow();
            for (key, set) in self.sets.sets.write().iter_mut() {
                if set.animations.is_empty() && set.transitions.is_empty() {
                    continue;
                }
                let Some((target, pseudo_element)) = rooted_nodes
                    .get(&NoTrace(key.node))
                    .and_then(|node| node.downcast::<Element>())
                    .map(|element| {
                        transition_part_of(element)
                            .map(|(root, part)| (root, Some(part)))
                            .unwrap_or_else(|| (DomRoot::from_ref(element), key.pseudo_element))
                    })
                    .filter(|(target, pseudo_element)| condition(target, *pseudo_element))
                else {
                    continue;
                };
                let mut add = |id, name: DOMString, is_transition, timing, keyframes| {
                    all_found.push(Found {
                        target: target.clone(),
                        pseudo_element,
                        id,
                        name,
                        is_transition,
                        timing,
                        keyframes,
                    });
                };
                for transition in &mut set.transitions {
                    if transition.script.timing.is_some() ||
                        matches!(
                            transition.state,
                            AnimationState::Canceled | AnimationState::Finished
                        )
                    {
                        continue;
                    }
                    let name = transition.property_animation.property_id().name().into();
                    let timing = transition.share_timing();
                    let keyframes = transition.keyframes_for_script();
                    add(transition.id, name, true, timing, keyframes);
                }
                for animation in &mut set.animations {
                    if animation.script.is_known || animation.state == AnimationState::Canceled
                    {
                        continue;
                    }
                    animation.script.is_known = true;
                    let name = DOMString::from(&*animation.name);
                    let timing = animation.share_timing();
                    let keyframes = animation.keyframes_for_script();
                    add(animation.id, name, false, timing, keyframes);
                }
            }
        }
        for found in all_found {
            let effect = KeyframeEffect::of_stylesheet(
                cx,
                window,
                &found.target,
                found.pseudo_element,
                found.keyframes,
                &found.timing.read(),
            );
            let animation = ScriptedAnimation::of_stylesheet(
                cx,
                window,
                &effect,
                found.id,
                found.name,
                found.is_transition,
                found.timing,
            );
            self.of_stylesheets
                .borrow_mut()
                .push(Dom::from_ref(&*animation));
            self.scripted.borrow_mut().push(Dom::from_ref(&*animation));
        }
    }

    /// Changes what the style threads know of an animation or transition of a stylesheet. Returns
    /// whether they still have it.
    fn change_in_style(
        &self,
        animation: &ScriptedAnimation,
        change: impl FnOnce(&mut AnimationState, &mut ScriptAccess),
    ) -> bool {
        let Some(id) = animation.id_in_style() else {
            return false;
        };
        for set in self.sets.sets.write().values_mut() {
            for transition in &mut set.transitions {
                if transition.id == id && transition.state != AnimationState::Canceled {
                    change(&mut transition.state, &mut transition.script);
                    set.dirty = true;
                    return true;
                }
            }
            for animation in &mut set.animations {
                if animation.id == id && animation.state != AnimationState::Canceled {
                    change(&mut animation.state, &mut animation.script);
                    set.dirty = true;
                    return true;
                }
            }
        }
        false
    }

    /// What the styles say about an animation that follows scrolling.
    pub(crate) fn progress_style(&self, id: u64) -> Option<Box<ProgressStyle>> {
        self.sets
            .sets
            .read()
            .values()
            .flat_map(|set| &set.animations)
            .find(|animation| animation.id == id)
            .and_then(|animation| animation.progress.clone())
    }

    /// From now on, the styles don't decide about the timeline of an animation any more.
    pub(crate) fn note_other_timeline(&self, animation: &ScriptedAnimation) {
        self.change_in_style(animation, |_, script| script.has_other_timeline = true);
    }

    /// The object for a timeline of the stylesheets. Animations that follow one with the same name
    /// have the same.
    pub(crate) fn timeline_of_style(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        source: &ProgressSource,
        animation: &ScriptedAnimation,
        is_named: bool,
    ) -> DomRoot<ScrollTimeline> {
        let known = {
            let resolver = ProgressResolver::new(window, cx.no_gc());
            self.of_stylesheets
                .borrow()
                .iter()
                .filter(|other| is_named || std::ptr::eq(&***other, animation))
                .filter_map(|animation| animation.last_timeline())
                .find(|timeline| timeline.follows(&resolver).as_ref() == Some(source))
        };
        known.unwrap_or_else(|| ScrollTimeline::of_style(cx, window, source))
    }

    /// Looks how far the page and its boxes are scrolled, at the last layout, and moves the
    /// animations that follow that. Returns whether there is something to lay out again.
    ///
    /// <https://drafts.csswg.org/scroll-animations-1/#html-processing-model>
    pub(crate) fn update_progress_timelines(
        &self,
        no_gc: &NoGC,
        window: &Window,
        now: f64,
    ) -> bool {
        let has_any = self
            .sets
            .sets
            .read()
            .values()
            .any(|set| set.animations.iter().any(|animation| animation.progress.is_some())) ||
            self.scripted
                .borrow()
                .iter()
                .any(|animation| animation.timing().read().follows_progress());
        if !has_any {
            return false;
        }

        let mut resolver = ProgressResolver::new(window, no_gc);
        let mut is_changed = false;
        let mut started = Vec::new();
        {
            let rooted_nodes = self.rooted_animation_nodes.borrow();
            let of_stylesheets = self.of_stylesheets.borrow();
            let mut sets = self.sets.sets.write();
            for (key, set) in sets.iter_mut() {
                for animation in &mut set.animations {
                    let (Some(progress), Some(timing)) =
                        (&animation.progress, &animation.script.timing)
                    else {
                        continue;
                    };
                    if animation.state == AnimationState::Canceled ||
                        animation.script.has_other_timeline ||
                        !timing.read().follows_progress()
                    {
                        continue;
                    }
                    let Some(node) = rooted_nodes.get(&NoTrace(key.node)) else {
                        continue;
                    };
                    let Some(element) = node.downcast::<Element>() else {
                        continue;
                    };
                    let geometry = resolver
                        .resolve(&progress.timeline, element, key.pseudo_element.is_some())
                        .and_then(|source| resolver.measure(&source));
                    let object = of_stylesheets
                        .iter()
                        .find(|object| object.id_in_style() == Some(animation.id));
                    let (time, times) = match &geometry {
                        Some(geometry) => {
                            let times = match object.map(|object| object.range(Some(progress))) {
                                Some((start, end)) => geometry.times(&start, &end),
                                None => geometry.times(&progress.range_start, &progress.range_end),
                            };
                            (Some(geometry.time()), times)
                        },
                        None => (None, timing.read().range),
                    };
                    let is_at_edge = geometry.as_ref().is_some_and(|geometry| geometry.is_at_edge());
                    let (mut has_moved, has_started) =
                        timing.write().follow(time, times, is_at_edge);
                    if has_started {
                        started.push(animation.id);
                    }
                    if let Some(geometry) = geometry &&
                        !progress.keyframes.is_empty()
                    {
                        let offsets: Vec<_> = progress
                            .keyframes
                            .iter()
                            .map(|keyframe| geometry.keyframe_offset(keyframe, times))
                            .collect();
                        if offsets != animation.keyframe_offsets {
                            animation.keyframe_offsets = offsets;
                            set.style_attribute_changed = true;
                            has_moved = true;
                        }
                    }
                    if has_moved {
                        is_changed = true;
                        set.dirty = true;
                        node.dirty(no_gc, NodeDamage::Style);
                    }
                }
            }
        }

        let scripted: Vec<_> = self
            .scripted
            .borrow()
            .iter()
            .filter(|animation| animation.timing().read().follows_progress())
            .map(|animation| animation.as_rooted())
            .collect();
        for animation in scripted {
            let mut has_started = animation
                .id_in_style()
                .is_some_and(|id| started.contains(&id));
            if let Some(timeline) = animation.scroll_timeline() {
                let geometry = timeline.sample(&resolver, now);
                let (time, times) = match &geometry {
                    Some(geometry) => {
                        let (start, end) = animation.range(None);
                        (Some(geometry.time()), geometry.times(&start, &end))
                    },
                    None => (None, animation.timing().read().range),
                };
                if let Some(effect) = animation.keyframe_effect() &&
                    animation.place_keyframes(&effect, geometry.as_ref())
                {
                    is_changed = true;
                    self.add_scripted_animation(no_gc, window, &animation, true);
                }
                let is_at_edge = geometry.is_some_and(|geometry| geometry.is_at_edge());
                let has_moved;
                (has_moved, has_started) =
                    animation.timing().write().follow(time, times, is_at_edge);
                if has_moved {
                    is_changed = true;
                    if let Some(effect) = animation.keyframe_effect() &&
                        let (Some(key), Some(target)) = (effect.key(), effect.styled_element())
                    {
                        if let Some(set) = self.sets.sets.write().get_mut(&key) {
                            set.dirty = true;
                        }
                        target.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
                    }
                }
            }
            if has_started {
                self.started
                    .borrow_mut()
                    .push(Dom::from_ref(&*animation));
            }
            animation.forget_end_if_moved_back(now);
        }
        is_changed
    }

    /// Notes what scrolling has done to the animations of an element, and what scripts are told
    /// about it. Unlike with time, they can begin and end again and again.
    ///
    /// <https://drafts.csswg.org/css-animations-2/#event-dispatch>
    fn update_phases_of_progress(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in &mut set.animations {
            let Some(timing) = animation.script.timing.clone() else {
                continue;
            };
            let timing = timing.read();
            if !timing.follows_progress() || animation.state == AnimationState::Canceled {
                continue;
            }
            let state = if timing.is_play_pending || timing.current_time(now).is_none() {
                AnimationState::Pending
            } else if timing.is_over(now) {
                AnimationState::Finished
            } else if timing.has_started(now) {
                AnimationState::Running
            } else {
                AnimationState::Pending
            };
            let has_begun = state != AnimationState::Pending;
            drop(timing);
            let old = std::mem::replace(&mut animation.state, state.clone());
            if old == state {
                continue;
            }
            let was_running = old == AnimationState::Running;
            if !was_running && (has_begun || old == AnimationState::Finished) {
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationStart,
                    now,
                    pipeline_id,
                );
            }
            if state != AnimationState::Running {
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationEnd,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Tells scripts that style changes have ended animations of stylesheets early.
    fn cancel_animations_of_stylesheets(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let is_cancelled = |animation: &Dom<ScriptedAnimation>| {
            animation.id_in_style().is_some_and(|id| ids.contains(&id))
        };
        let mut cancelled = self.cancelled.borrow_mut();
        for animation in self.of_stylesheets.borrow().iter().filter(|a| is_cancelled(a)) {
            // If the script has done it, it is on the list already.
            if animation.cancel_by_style() {
                cancelled.push(animation.clone());
            }
        }
        for animations in [&self.scripted, &self.of_stylesheets] {
            animations
                .borrow_mut()
                .retain(|animation| !is_cancelled(animation));
        }
    }

    /// Takes care of an animation that a script has started or changed.
    pub(crate) fn add_scripted_animation(
        &self,
        no_gc: &NoGC,
        window: &Window,
        animation: &ScriptedAnimation,
        has_new_keyframes: bool,
    ) {
        if !self
            .scripted
            .borrow()
            .iter()
            .any(|other| other.number() == animation.number())
        {
            self.scripted.borrow_mut().push(Dom::from_ref(animation));
        }
        // One of a stylesheet keeps its keyframes until the script gives it others.
        let is_of_style = self.change_in_style(animation, |_, script| {
            script.has_other_keyframes |= has_new_keyframes;
        }) && !has_new_keyframes &&
            !animation.has_other_keyframes();
        if is_of_style {
            if let Some(target) = animation.keyframe_effect().and_then(|effect| effect.styled_element()) {
                target.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
            }
        } else if let Some(effect) = animation.keyframe_effect() &&
            let Some(key) = effect.key() &&
            let Some(target) = effect.styled_element()
        {
            let node = target.upcast::<Node>();
            // Changes of an element that is in no page do not matter to the style threads.
            node.set_flag(NodeFlags::HAS_EVER_ANIMATED, true);
            self.rooted_animation_nodes
                .borrow_mut()
                .entry(NoTrace(key.node))
                .or_insert_with(|| Dom::from_ref(node));
            let mut sets = self.sets.sets.write();
            let set = sets.entry(key).or_default();
            let place = set
                .scripted
                .iter()
                .position(|other| other.id == animation.number());
            match place {
                Some(place) if has_new_keyframes => {
                    set.scripted[place] = animation.for_style().expect("It has an effect");
                },
                Some(_) => {},
                None => set.scripted.extend(animation.for_style()),
            }
            set.dirty = true;
            drop(sets);
            node.dirty(no_gc, NodeDamage::Style);
        }
        self.update_running_animations_presence(window, true);
    }

    /// Takes the effect of an animation away from its element.
    pub(crate) fn remove_scripted_effect(&self, no_gc: &NoGC, animation: &ScriptedAnimation) {
        self.change_in_style(animation, |_, script| script.has_other_keyframes = true);
        let Some(effect) = animation.keyframe_effect() else {
            return;
        };
        let (Some(key), Some(target)) = (effect.key(), effect.styled_element()) else {
            return;
        };
        if let Some(set) = self.sets.sets.write().get_mut(&key) {
            set.scripted.retain(|other| other.id != animation.number());
            set.dirty = true;
        }
        target.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
    }

    pub(crate) fn cancel_scripted_animation(
        &self,
        no_gc: &NoGC,
        window: &Window,
        animation: &ScriptedAnimation,
    ) {
        self.remove_scripted_effect(no_gc, animation);
        self.change_in_style(animation, |state, _| *state = AnimationState::Canceled);
        for animations in [&self.scripted, &self.of_stylesheets] {
            animations
                .borrow_mut()
                .retain(|other| other.number() != animation.number());
        }
        self.cancelled.borrow_mut().push(Dom::from_ref(animation));
        self.update_running_animations_presence(window, true);
    }

    /// Starts new animations of scripts, and finds the ones that have ended.
    fn update_scripted_animations(
        &self,
        sets: &mut style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
        now: f64,
    ) {
        self.scripted.borrow_mut().retain(|animation| {
            if animation.start_if_pending(now) {
                self.started.borrow_mut().push(animation.clone());
            }
            if !animation.timing().read().has_ended(now) {
                return true;
            }
            if animation.has_newly_ended(now) {
                self.ended.borrow_mut().push(animation.clone());
            }
            // One can scroll back.
            if animation.timing().read().follows_progress() {
                return true;
            }
            let set = animation
                .keyframe_effect()
                .and_then(|effect| sets.get_mut(&effect.key()?));
            if let Some(set) = set &&
                let Some(place) = set
                    .scripted
                    .iter()
                    .position(|other| other.id == animation.number())
            {
                if animation.timing().read().is_in_effect(now) {
                    // It hides what older ones have left. Otherwise they would pile up.
                    let newest = set.scripted[place].clone();
                    let mut index = 0;
                    set.scripted.retain(|other| {
                        index += 1;
                        index > place ||
                            !newest.covers(other) ||
                            !other.timing.read().has_ended(now)
                    });
                } else {
                    set.scripted.remove(place);
                }
                set.dirty = true;
            }
            false
        });
    }

    /// Sanderling: whether one of these has an animation or a transition that has not ended.
    pub(crate) fn has_active_animations_of(&self, nodes: &[OpaqueNode]) -> bool {
        let is_active =
            |state: &AnimationState| !matches!(state, AnimationState::Finished | AnimationState::Canceled);
        let sets = self.sets.sets.read();
        let of_stylesheets = nodes.iter().any(|node| {
            sets.iter()
                .filter(|(key, _)| key.node == *node)
                .any(|(_, set)| {
                    set.animations.iter().any(|animation| is_active(&animation.state)) ||
                        set.transitions.iter().any(|transition| is_active(&transition.state))
                })
        });
        of_stylesheets ||
            self.scripted.borrow().iter().any(|animation| {
                (animation.id_in_style().is_none() || animation.timing().read().is_paused()) &&
                    animation
                        .keyframe_effect()
                        .and_then(|effect| effect.key())
                        .is_some_and(|key| nodes.contains(&key.node))
            })
    }

    pub(crate) fn has_events(&self) -> bool {
        !self.pending_events.borrow().is_empty() || self.has_news_for_scripts()
    }

    fn has_news_for_scripts(&self) -> bool {
        [&self.started, &self.ended, &self.cancelled]
            .iter()
            .any(|animations| !animations.borrow().is_empty())
    }

    fn tell_scripts(&self, cx: &mut js::context::JSContext) {
        let take = |animations: &DomRefCell<Vec<Dom<ScriptedAnimation>>>| {
            std::mem::take(&mut *animations.borrow_mut())
                .iter()
                .map(|animation| animation.as_rooted())
                .collect::<Vec<_>>()
        };
        let (started, ended, cancelled) =
            (take(&self.started), take(&self.ended), take(&self.cancelled));
        for animation in started {
            animation.tell_about_start(cx);
        }
        for animation in cancelled {
            animation.tell_about_cancel(cx);
        }
        for animation in ended {
            animation.tell_about_end(cx);
        }
    }

    // Mark all animations dirty, if they haven't been marked dirty since the
    // specified `current_timeline_value`. Returns true if animations were marked
    // dirty or false otherwise.
    pub(crate) fn mark_animating_nodes_as_dirty(
        &self,
        no_gc: &NoGC,
        current_timeline_value: f64,
    ) -> bool {
        if current_timeline_value <= self.timeline_value_at_last_dirty.get() {
            return false;
        }
        self.timeline_value_at_last_dirty
            .set(current_timeline_value);

        let sets = self.sets.sets.read();
        let rooted_nodes = self.rooted_animation_nodes.borrow();
        for node in sets
            .iter()
            .filter(|(_, set)| set.follows_time())
            .filter_map(|(key, _)| rooted_nodes.get(&NoTrace(key.node)))
        {
            node.dirty(no_gc, NodeDamage::Style);
        }

        true
    }

    pub(crate) fn update_for_new_timeline_value(&self, window: &Window, now: f64) {
        let pipeline_id = window.pipeline_id();
        let mut sets = self.sets.sets.write();

        for (key, set) in sets.iter_mut() {
            self.update_phases_of_progress(key, set, now, pipeline_id);
            self.start_pending_animations(key, set, now, pipeline_id);

            // When necessary, iterate our running animations to the next iteration.
            if now > self.timeline_value_at_last_dirty.get() {
                for animation in set.animations.iter_mut() {
                    if animation.iterate_if_necessary(now) {
                        self.add_animation_event(
                            key,
                            animation,
                            TransitionOrAnimationEventType::AnimationIteration,
                            now,
                            pipeline_id,
                        );
                    }
                }
            }

            self.finish_running_animations(key, set, now, pipeline_id);
        }

        self.update_scripted_animations(&mut sets, now);
        self.unroot_unused_nodes(&sets);
    }

    /// Added for Sanderling: the `style` attribute of an element is about to change. Its CSS
    /// animations then work out their keyframes again.
    pub(crate) fn style_attribute_changes(&self, node: &Node) {
        if !node.get_flag(NodeFlags::HAS_EVER_ANIMATED) {
            return;
        }
        let mut sets = self.sets.sets.write();
        for pseudo_element in [
            None,
            Some(PseudoElement::Before),
            Some(PseudoElement::After),
            Some(PseudoElement::Backdrop),
        ] {
            let key = AnimationSetKey::new(node.to_opaque(), pseudo_element);
            if let Some(set) = sets.get_mut(&key) {
                set.style_attribute_changed = true;
            }
        }
    }

    /// Cancel animations for the given node, if any exist.
    pub(crate) fn cancel_animations_for_node(&self, node: &Node) {
        if !node.get_flag(NodeFlags::HAS_EVER_ANIMATED) {
            return;
        }

        let opaque_node = node.to_opaque();
        let animation_keys = [
            AnimationSetKey::new_for_non_pseudo(opaque_node),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::Before),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::After),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::Backdrop),
        ];

        let mut animations = self.sets.sets.write();
        for key in animation_keys {
            if let Some(set) = animations.get_mut(&key) {
                set.cancel_all_animations();
                // Those that end go on, because scripts may wait for it.
                set.scripted.retain(|animation| {
                    let timing = animation.timing.read();
                    let is_endless =
                        timing.end_time().is_infinite() || timing.follows_progress();
                    drop(timing);
                    if is_endless {
                        self.scripted
                            .borrow_mut()
                            .retain(|other| other.number() != animation.id);
                    }
                    !is_endless
                });
            }
        }

        self.animating_images().write().remove(opaque_node);
        self.rooted_image_nodes
            .borrow_mut()
            .remove(&NoTrace(opaque_node));
    }

    /// This does five things:
    ///  - Cancel animations for any nodes that are no longer being rendered or delegating rendering.
    ///  - Process any new animations that were discovered after reflow.
    ///  - Collect pending events for any animations that changed state.
    ///  - Root any nodes with newly animating images
    ///  - Schedule an image update for newly animating images
    pub(crate) fn do_post_reflow_update(
        &self,
        window: &Window,
        now: f64,
        layout_was_deferred: bool,
    ) {
        let mut sets = self.sets.sets.write();
        // Sanderling: skip box-existence cancellation when layout was deferred by a style-only
        // flush, since newly inserted or newly shown elements have not built layout boxes yet.
        if !layout_was_deferred {
            let rooted_nodes = self.rooted_animation_nodes.borrow();
            for (key, set) in sets.iter_mut() {
                if rooted_nodes
                    .get(&NoTrace(key.node))
                    .is_some_and(|node| {
                        !is_shown(node, key.pseudo_element) &&
                            !(set.animates_display() && is_in_shown_element(node, key.pseudo_element))
                    })
                {
                    set.cancel_all_animations();
                }
            }
        }

        let pipeline_id = window.pipeline_id();
        self.root_newly_animating_dom_nodes(&sets);

        let mut cancelled = Vec::new();
        for (key, set) in sets.iter_mut() {
            self.handle_canceled_animations(key, set, now, pipeline_id, &mut cancelled);
            self.handle_new_animations(key, set, now, pipeline_id);
        }

        self.cancel_animations_of_stylesheets(&cancelled);
        self.forget_old_animations_of_stylesheets(&sets);

        // Remove empty states from our collection of states in order to free
        // up space as soon as we are no longer tracking any animations for
        // a node.
        sets.retain(|_, state| !state.is_empty());
        let have_running_animations = self.has_running_animations(&sets, now);

        self.update_running_animations_presence(window, have_running_animations);

        // Cancel animations for any images that are no longer rendering.
        if !layout_was_deferred {
            self.rooted_image_nodes
                .borrow_mut()
                .retain(|opaque_node, node| {
                    if node.is_being_rendered(None) {
                        return true;
                    }
                    self.animating_images.write().remove(opaque_node.0);
                    false
                });
        }

        if self.animating_images().write().clear_dirty() {
            self.root_nodes_with_newly_animating_images();
            self.maybe_schedule_image_animation_update(window, now);
        }
    }

    /// Finished transitions disappear from their elements at some time.
    fn forget_old_animations_of_stylesheets(
        &self,
        sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
    ) {
        let mut animations = self.of_stylesheets.borrow_mut();
        if animations.is_empty() {
            return;
        }
        let known: style::FxHashSet<u64> = sets
            .values()
            .flat_map(|set| {
                let transitions = set.transitions.iter().map(|transition| transition.id);
                transitions.chain(set.animations.iter().map(|animation| animation.id))
            })
            .collect();
        animations.retain(|animation| {
            animation
                .id_in_style()
                .is_some_and(|id| known.contains(&id))
        });
    }

    pub(crate) fn update_active_image_animation_frames(&self, window: &Window, now: f64) {
        if self.animating_images.read().is_empty() {
            return;
        }

        let updates = self
            .animating_images
            .write()
            .node_to_state_map
            .values_mut()
            .filter_map(|state| {
                if !state.update_frame_for_animation_timeline_value(now) {
                    return None;
                }

                let image = &state.image;
                let frame = image
                    .frame_data(state.active_frame)
                    .expect("No frame found")
                    .clone();
                if let Some(mut descriptor) =
                    image.webrender_image_descriptor_and_offset_for_frame()
                {
                    descriptor.offset = frame.byte_range.start as i32;
                    Some(ImageUpdate::UpdateImageForAnimation(
                        image.id.unwrap(),
                        descriptor,
                    ))
                } else {
                    error!("Doing normal image update which will be slow!");
                    None
                }
            })
            .collect();
        window
            .paint_api()
            .update_images(window.webview_id().into(), updates);

        self.maybe_schedule_image_animation_update(window, now);
    }

    fn root_nodes_with_newly_animating_images(&self) {
        let mut rooted_nodes = self.rooted_image_nodes.borrow_mut();
        for opaque_node in self.animating_images.read().node_to_state_map.keys() {
            root_node_and_mark_as_having_animated(&mut rooted_nodes, *opaque_node);
        }
    }

    fn maybe_schedule_image_animation_update(&self, window: &Window, now: f64) {
        with_script_thread(|script_thread| {
            if let Some(current_timer_id) = self.image_callback_timer_id.take() {
                self.image_callback_timer_id.set(None);
                script_thread.cancel_timer(current_timer_id);
            }

            if let Some(duration) = self.duration_to_next_image_animation_frame(now) {
                let trusted_window = Trusted::new(window);
                let timer_id = script_thread.schedule_timer(timers::TimerEventRequest {
                    callback: Box::new(move || {
                        let window = trusted_window.root();
                        window.Document().set_has_pending_animated_image_update();
                    }),
                    duration,
                });
                self.image_callback_timer_id.set(Some(timer_id));
            }
        })
    }

    fn duration_to_next_image_animation_frame(&self, now: f64) -> Option<Duration> {
        self.animating_images
            .read()
            .node_to_state_map
            .values()
            .filter_map(|state| state.duration_to_next_frame(now))
            .min()
    }

    fn update_running_animations_presence(&self, window: &Window, new_value: bool) {
        let had_running_animations = self.has_running_animations.get();
        if new_value == had_running_animations {
            return;
        }

        self.has_running_animations.set(new_value);

        // Sanderling: a script can force many layouts one after the other, in each of which a
        // transition starts or ends. No frame comes in between, so the last state is enough. Each
        // message wakes another thread.
        if self.will_tell_presence.replace(true) {
            return;
        }
        let trusted_window = Trusted::new(window);
        window
            .as_global_scope()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(tell_presence_of_animations: move || {
                let window = trusted_window.root();
                let document = window.Document();
                let manager = document.animation_manager();
                manager.will_tell_presence.set(false);
                manager.handle_animation_presence_or_pending_events_change(&window);
            }));
    }

    fn handle_animation_presence_or_pending_events_change(&self, window: &Window) {
        let has_running_animations = self.has_running_animations.get();
        let has_pending_events =
            !self.pending_events.borrow().is_empty() || self.has_news_for_scripts();

        // Do not send the AnimationCallbacksAbsent state until all pending
        // animation events are delivered.
        let state = match has_running_animations || has_pending_events {
            true => AnimationsPresentState::AnimationsPresent,
            false => AnimationsPresentState::NoAnimationsPresent,
        };
        window.send_to_constellation(ScriptToConstellationMessage::ChangeRunningAnimationsState(
            state,
        ));
    }

    /// Sanderling: whether the next frame has to come although nothing else asks for it. The count
    /// below knows nothing of the animations that scripts make.
    pub(crate) fn needs_next_frame(&self) -> bool {
        self.has_running_animations.get() || self.running_animation_count() != 0
    }

    pub(crate) fn running_animation_count(&self) -> usize {
        self.sets
            .sets
            .read()
            .values()
            .map(|state| state.running_animation_and_transition_count())
            .sum()
    }

    /// Walk through the list of pending animations and start all of the ones that
    /// have left the delay phase.
    fn start_pending_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        // A script can start one again that was over.
        for animation in set.animations.iter_mut() {
            if animation.state == AnimationState::Finished &&
                !animation.follows_progress() &&
                animation.script.timing.is_some() &&
                !animation.has_ended(now)
            {
                animation.state = AnimationState::Pending;
                set.dirty = true;
            }
        }
        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Finished &&
                transition.script.timing.is_some() &&
                !transition.has_ended(now)
            {
                transition.state = AnimationState::Pending;
                set.dirty = true;
            }
        }

        for animation in set.animations.iter_mut() {
            if animation.state == AnimationState::Pending &&
                !animation.follows_progress() &&
                animation.has_started(now)
            {
                animation.state = AnimationState::Running;
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationStart,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Pending && transition.has_started(now) {
                transition.state = AnimationState::Running;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionStart,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Walk through the list of running animations and remove all of the ones that
    /// have ended.
    fn finish_running_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            if animation.state == AnimationState::Running &&
                !animation.follows_progress() &&
                animation.has_ended(now)
            {
                animation.state = AnimationState::Finished;
                set.dirty = true;
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationEnd,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Running && transition.has_ended(now) {
                transition.state = AnimationState::Finished;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionEnd,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Send events for canceled animations. Currently this only handles canceled
    /// transitions, but eventually this should handle canceled CSS animations as
    /// well.
    fn handle_canceled_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
        known_to_scripts: &mut Vec<u64>,
    ) {
        for transition in &set.transitions {
            if transition.state == AnimationState::Canceled {
                if transition.script.timing.is_some() {
                    known_to_scripts.push(transition.id);
                }
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        for animation in &set.animations {
            if animation.state == AnimationState::Canceled {
                // One that is over and leaves nothing behind stays so for scripts.
                let is_gone = animation.was_over && !animation.fills_forwards();
                if animation.script.is_known && !is_gone {
                    known_to_scripts.push(animation.id);
                }
                if animation.was_over {
                    continue;
                }
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        set.clear_canceled_animations();
    }

    fn handle_new_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        // An agent does not watch, and would only wait for what fades in.
        let skips_ahead = embedder_traits::SKIPS_ANIMATIONS.load(Ordering::Relaxed);
        let is_short = |end: f64| end - now <= LONGEST_SKIPPED;
        for animation in set.animations.iter_mut() {
            let is_once = matches!(&animation.iteration_state,
                KeyframesIterationState::Finite(_, count) if *count <= 1.0);
            if skips_ahead &&
                animation.is_new &&
                animation.progress.is_none() &&
                animation.state == AnimationState::Pending &&
                is_once &&
                is_short(animation.started_at + animation.duration)
            {
                animation.started_at = now - animation.duration;
            }
            animation.is_new = false;
        }

        for transition in set.transitions.iter_mut() {
            if transition.is_new {
                let duration = transition.property_animation.duration;
                if skips_ahead && is_short(transition.start_time + duration) {
                    transition.start_time = now - duration;
                }
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionRun,
                    now,
                    pipeline_id,
                );
                transition.is_new = false;
            }
        }
    }

    /// Ensure that all nodes with new animations are rooted. This should be called
    /// immediately after a restyle, to ensure that these addresses are still valid.
    fn root_newly_animating_dom_nodes(
        &self,
        sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
    ) {
        let mut rooted_nodes = self.rooted_animation_nodes.borrow_mut();
        for (key, set) in sets.iter() {
            let opaque_node = key.node;
            if rooted_nodes.contains_key(&NoTrace(opaque_node)) {
                continue;
            }

            if set.animations.iter().any(|animation| animation.is_new) ||
                set.transitions.iter().any(|transition| transition.is_new)
            {
                root_node_and_mark_as_having_animated(&mut rooted_nodes, opaque_node);
            }
        }
    }

    // Unroot any nodes that we have rooted but are no longer tracking animations for.
    fn unroot_unused_nodes(&self, sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>) {
        let pending_events = self.pending_events.borrow();
        let nodes: style::FxHashSet<OpaqueNode> = sets.keys().map(|key| key.node).collect();
        let pending_nodes: style::FxHashSet<OpaqueNode> =
            pending_events.iter().map(|event| event.node).collect();
        self.rooted_animation_nodes
            .borrow_mut()
            .retain(|node, _| nodes.contains(&node.0) || pending_nodes.contains(&node.0));
    }

    fn add_transition_event(
        &self,
        key: &AnimationSetKey,
        transition: &Transition,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::TransitionRun |
            TransitionOrAnimationEventType::TransitionStart => transition
                .property_animation
                .duration
                .min((-transition.delay).max(0.)),
            TransitionOrAnimationEventType::TransitionEnd => transition.property_animation.duration,
            TransitionOrAnimationEventType::TransitionCancel => {
                (now - transition.start_time).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element,
                property_or_animation_name: transition
                    .property_animation
                    .property_id()
                    .name()
                    .into(),
                elapsed_time,
                id: transition.id,
            });
    }

    fn add_animation_event(
        &self,
        key: &AnimationSetKey,
        animation: &Animation,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        let iteration_index = match animation.iteration_state {
            KeyframesIterationState::Finite(current, _) |
            KeyframesIterationState::Infinite(current) => current,
        };

        let active_duration = match animation.iteration_state {
            KeyframesIterationState::Finite(_, max) => max * animation.duration,
            KeyframesIterationState::Infinite(_) => f64::MAX,
        };

        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::AnimationStart => {
                (-animation.delay).max(0.).min(active_duration)
            },
            TransitionOrAnimationEventType::AnimationIteration => {
                iteration_index * animation.duration
            },
            TransitionOrAnimationEventType::AnimationEnd => {
                (iteration_index * animation.duration) + animation.current_iteration_duration()
            },
            TransitionOrAnimationEventType::AnimationCancel => {
                (iteration_index * animation.duration) + (now - animation.started_at).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element,
                property_or_animation_name: animation.name.clone(),
                elapsed_time,
                id: animation.id,
            });
    }

    /// An implementation of the final steps of
    /// <https://drafts.csswg.org/web-animations-1/#update-animations-and-send-events>.
    pub(crate) fn send_pending_events(&self, window: &Window, cx: &mut js::context::JSContext) {
        let had_news = self.has_news_for_scripts();
        self.tell_scripts(cx);

        // > 4. Let events to dispatch be a copy of doc’s pending animation event queue.
        // > 5. Clear doc’s pending animation event queue.
        //
        // Take all of the events here, in case sending one of these events
        // triggers adding new events by forcing a layout.
        let events = std::mem::take(&mut *self.pending_events.safe_borrow_mut(cx.no_gc()));
        if events.is_empty() {
            if had_news {
                self.handle_animation_presence_or_pending_events_change(window);
            }
            return;
        }

        // > 6. Perform a stable sort of the animation events in events to dispatch as follows:
        // >    1. Sort the events by their scheduled event time such that events that were
        // >       scheduled to occur earlier sort before events scheduled to occur later, and
        // >       events whose scheduled event time is unresolved sort before events with a
        // >       resolved scheduled event time.
        // >    2. Within events with equal scheduled event times, sort by their composite
        // >       order.
        //
        // TODO: Sorting of animation events isn't done yet.

        // 7. Dispatch each of the events in events to dispatch at their corresponding
        // target using the order established in the previous step.
        for event in events.into_iter() {
            // We root the node here to ensure that sending this event doesn't
            // unroot it as a side-effect.
            let node = match self
                .rooted_animation_nodes
                .borrow()
                .get(&NoTrace(event.node))
            {
                Some(node) => DomRoot::from_ref(&**node),
                None => {
                    warn!("Tried to send an event for an unrooted node");
                    continue;
                },
            };

            // Sanderling: for scripts, those of view transitions happen on the root.
            let transition_part = node.downcast::<Element>().and_then(transition_part_of);
            let (node, pseudo_element) = match transition_part {
                Some((root, part)) => (DomRoot::upcast(root), Some(part)),
                None => (node, event.pseudo_element),
            };

            let event_atom = match event.event_type {
                TransitionOrAnimationEventType::AnimationEnd => atom!("animationend"),
                TransitionOrAnimationEventType::AnimationStart => atom!("animationstart"),
                TransitionOrAnimationEventType::AnimationCancel => atom!("animationcancel"),
                TransitionOrAnimationEventType::AnimationIteration => atom!("animationiteration"),
                TransitionOrAnimationEventType::TransitionCancel => atom!("transitioncancel"),
                TransitionOrAnimationEventType::TransitionEnd => atom!("transitionend"),
                TransitionOrAnimationEventType::TransitionRun => atom!("transitionrun"),
                TransitionOrAnimationEventType::TransitionStart => atom!("transitionstart"),
            };
            let parent = EventInit {
                bubbles: true,
                cancelable: false,
                composed: false,
            };

            let property_or_animation_name =
                TracedDOMString::from(event.property_or_animation_name).root();
            let pseudo_element = pseudo_element
                .map_or_else(DOMString::new, |pseudo_element| {
                    DOMString::from(pseudo_element.to_css_string())
                });
            let elapsed_time = Finite::new(event.elapsed_time as f32).unwrap();
            let window = node.owner_window();

            if event.event_type.is_transition_event() {
                let event_init = TransitionEventInit {
                    parent,
                    propertyName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                    animation: None,
                };
                let transition_event =
                    TransitionEvent::new(cx, &window, event_atom, &event_init);
                transition_event.set_id_in_style(event.id);
                transition_event
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            } else {
                let event_init = AnimationEventInit {
                    parent,
                    animationName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                    animation: None,
                };
                let animation_event = AnimationEvent::new(cx, &window, event_atom, &event_init);
                animation_event.set_id_in_style(event.id);
                animation_event
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            }
        }

        if self.pending_events.borrow().is_empty() {
            self.handle_animation_presence_or_pending_events_change(window);
        }
    }
}

/// The type of transition event to trigger. These are defined by
/// CSS Transitions § 6.1 and CSS Animations § 4.2
#[derive(Clone, Debug, Deserialize, JSTraceable, MallocSizeOf, Serialize)]
pub(crate) enum TransitionOrAnimationEventType {
    /// "The transitionrun event occurs when a transition is created (i.e., when it
    /// is added to the set of running transitions)."
    TransitionRun,
    /// "The transitionstart event occurs when a transition’s delay phase ends."
    TransitionStart,
    /// "The transitionend event occurs at the completion of the transition. In the
    /// case where a transition is removed before completion, such as if the
    /// transition-property is removed, then the event will not fire."
    TransitionEnd,
    /// "The transitioncancel event occurs when a transition is canceled."
    TransitionCancel,
    /// "The animationstart event occurs at the start of the animation. If there is
    /// an animation-delay then this event will fire once the delay period has expired."
    AnimationStart,
    /// "The animationiteration event occurs at the end of each iteration of an
    /// animation, except when an animationend event would fire at the same time."
    AnimationIteration,
    /// "The animationend event occurs when the animation finishes"
    AnimationEnd,
    /// "The animationcancel event occurs when the animation stops running in a way
    /// that does not fire an animationend event..."
    AnimationCancel,
}

impl TransitionOrAnimationEventType {
    /// Whether or not this event is a transition-related event.
    pub(crate) fn is_transition_event(&self) -> bool {
        match *self {
            Self::TransitionRun |
            Self::TransitionEnd |
            Self::TransitionCancel |
            Self::TransitionStart => true,
            Self::AnimationEnd |
            Self::AnimationIteration |
            Self::AnimationStart |
            Self::AnimationCancel => false,
        }
    }
}

#[derive(Deserialize, JSTraceable, MallocSizeOf, Serialize)]
/// A transition or animation event.
pub(crate) struct TransitionOrAnimationEvent {
    /// The pipeline id of the layout task that sent this message.
    #[no_trace]
    pub(crate) pipeline_id: PipelineId,
    /// The type of transition event this should trigger.
    pub(crate) event_type: TransitionOrAnimationEventType,
    /// The address of the node which owns this transition.
    #[no_trace]
    pub(crate) node: OpaqueNode,
    /// The pseudo element for this transition or animation, if applicable.
    #[no_trace]
    pub(crate) pseudo_element: Option<PseudoElement>,
    /// The name of the property that is transitioning (in the case of a transition)
    /// or the name of the animation (in the case of an animation).
    #[no_trace]
    pub(crate) property_or_animation_name: Atom,
    /// The elapsed time property to send with this transition event.
    pub(crate) elapsed_time: f64,
    /// Added for Sanderling: the number of the animation or transition in the style system.
    pub(crate) id: u64,
}

/// Inserts [opaque_node] into [rooted_nodes], if it isn't already present. This should be
/// called immediately after a restyle, to ensure that these addresses are still valid.
fn root_node_and_mark_as_having_animated(
    rooted_nodes: &mut FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>,
    opaque_node: OpaqueNode,
) {
    #[expect(unsafe_code)]
    rooted_nodes.entry(NoTrace(opaque_node)).or_insert_with(|| {
        // SAFETY: This should be safe as this method is run directly after layout,
        // which should not remove any nodes.
        let address = UntrustedNodeAddress(opaque_node.0 as *const c_void);
        let node = unsafe { DomRoot::from_ref(&*from_untrusted_node_address(address)) };
        node.set_flag(NodeFlags::HAS_EVER_ANIMATED, true);
        node.as_traced()
    });
}

/// Sanderling: whether an element would have a box, if its own `display` let it. An animation that sets
/// `display: none` goes on.
fn is_in_shown_element(node: &Node, pseudo_element: Option<PseudoElement>) -> bool {
    if pseudo_element.is_some() {
        return is_shown(node, None);
    }
    node.GetParentNode()
        .is_some_and(|parent| parent.is::<Document>() || is_shown(&parent, None))
}

/// Sanderling: elements inside an inline `<svg>` have no boxes. They are shown if the outermost
/// `<svg>`, which is drawn as one image, has one.
fn is_shown(node: &Node, pseudo_element: Option<PseudoElement>) -> bool {
    node.is_being_rendered_or_delegates_rendering(pseudo_element) ||
        node.is::<SVGElement>() &&
            node.ancestors()
                .take_while(|ancestor| ancestor.is::<SVGElement>())
                .last()
                .is_some_and(|svg| svg.is_being_rendered_or_delegates_rendering(None))
}
