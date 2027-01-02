/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: scrolling that takes time, which Servo does not have. Scripts and
//! stylesheets can ask for it (`scroll-behavior`), and boxes with `scroll-snap-type` come to rest at
//! one of their snap positions. The script thread moves the box a little in each frame.

use std::cmp::Reverse;
use std::time::{Duration, Instant};

use app_units::Au;
use js::context::JSContext;
use layout_api::ScrollContainerQueryFlags;
use script_bindings::codegen::GenericBindings::WindowBinding::{ScrollBehavior, ScrollResult};
use script_bindings::inheritance::Castable;
use script_bindings::root::{Dom, DomRoot};
use style::computed_values::scroll_behavior::T as ComputedScrollBehavior;
use style::logical_geometry::WritingMode;
use style::values::computed::{
    NonNegativeLengthPercentageOrAuto, ScrollSnapAxis, ScrollSnapStop, ScrollSnapStrictness,
};
use style::values::specified::box_::ScrollSnapAlignKeyword;
use stylo_atoms::Atom;
use webrender_api::units::LayoutVector2D;

use super::scrolling_box::{ScrollingBox, ScrollingBoxSource};
use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    DocumentMethods, DocumentReadyState,
};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::event::Event;
use crate::dom::event::contentvisibilityautostatechangeevent::ContentVisibilityAutoStateChangeEvent;
use crate::dom::event::snapevent::SnapEvent;
use crate::dom::eventtarget::EventTarget;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits, from_untrusted_node_address};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::userscripts::is_agent_waiting;

/// How long a smooth scroll takes at least and at most.
const SHORTEST: Duration = Duration::from_millis(150);
const LONGEST: Duration = Duration::from_millis(450);

/// The user has stopped scrolling when nothing has moved for this long.
const REST: Duration = Duration::from_millis(100);

/// What moves less than this many pixels has not moved.
const NOTHING: f32 = 0.5;

/// From how many pixels on the user means to leave the snap position where the box was.
const MEANT: f32 = 20.;

/// A box that has not come to rest.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct OngoingScroll {
    /// The element that scrolls, or the document for the viewport.
    target: Dom<EventTarget>,
    #[no_trace]
    #[ignore_malloc_size_of = "small"]
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    Smooth {
        from: LayoutVector2D,
        to: LayoutVector2D,
        started: Instant,
        takes: Duration,
    },
    /// The user scrolls.
    ByHand {
        from: LayoutVector2D,
        moved: Instant,
    },
}

/// What asked for a scroll, which decides about the snap position.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ScrollIntention {
    /// To be at the position, or as near as possible.
    Position,
    /// To go some way from where the box is.
    Direction,
}

/// A box that rests at a snap position, and what it is aligned with. When the layout changes, it
/// follows. <https://drafts.csswg.org/css-scroll-snap-1/#re-snap>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct SnappedBox {
    target: Dom<EventTarget>,
    aligned_with: SnapTargets,
    #[no_trace]
    position: LayoutVector2D,
    /// What it will be aligned with if the user stops here, and what the last `scrollsnapchanging`
    /// and the last `scrollsnapchange` said.
    coming: SnapTargets,
    told_changing: SnapTargets,
    told_change: SnapTargets,
    /// For the two events, as they have targets in the block and in the inline axis.
    is_horizontal: bool,
}

/// The elements that a box is aligned with, horizontally and vertically.
#[derive(Clone, Default, JSTraceable, MallocSizeOf, PartialEq)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct SnapTargets {
    x: Option<Dom<Element>>,
    y: Option<Dom<Element>>,
}

type RootedSnapTargets = (Option<DomRoot<Element>>, Option<DomRoot<Element>>);

impl SnapTargets {
    fn new((x, y): &RootedSnapTargets) -> Self {
        Self {
            x: x.as_deref().map(Dom::from_ref),
            y: y.as_deref().map(Dom::from_ref),
        }
    }

    fn rooted(&self) -> RootedSnapTargets {
        let root = |element: &Option<Dom<Element>>| element.as_ref().map(|it| it.as_rooted());
        (root(&self.x), root(&self.y))
    }
}

/// A promise that a script got for smooth scrolls that it has started, which go on.
/// <https://drafts.csswg.org/cssom-view/#scrolling>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct AwaitedScrolls {
    promise: TracedPromise,
    targets: Vec<Dom<EventTarget>>,
}

fn eased(share: f32) -> f32 {
    share * share * (3. - 2. * share)
}

fn intention_of(from: LayoutVector2D, position: LayoutVector2D) -> ScrollIntention {
    match (position - from).length() < MEANT {
        true => ScrollIntention::Position,
        false => ScrollIntention::Direction,
    }
}

fn vector_of(target: &EventTarget, cx: &mut JSContext) -> LayoutVector2D {
    match target.downcast::<Element>() {
        Some(element) => element
            .owner_window()
            .scroll_offset_query(cx, element.upcast()),
        None => target
            .downcast::<Document>()
            .map(|document| document.window().scroll_offset(cx))
            .unwrap_or_default(),
    }
}

impl Document {
    /// Whether a scroll of this box goes on, so that it has not ended yet.
    pub(crate) fn is_scrolling(&self, target: &EventTarget) -> bool {
        self.ongoing_scrolls()
            .borrow()
            .iter()
            .any(|scroll| &*scroll.target == target)
    }

    pub(crate) fn is_scrolling_smoothly(&self, target: &EventTarget) -> bool {
        self.ongoing_scrolls()
            .borrow()
            .iter()
            .any(|scroll| &*scroll.target == target && matches!(scroll.kind, Kind::Smooth { .. }))
    }

    fn kind_of_scroll(&self, target: &EventTarget) -> Option<Kind> {
        let scrolls = self.ongoing_scrolls().borrow();
        let scroll = scrolls.iter().find(|scroll| &*scroll.target == target)?;
        Some(scroll.kind)
    }

    /// How far a smooth scroll of this box still has to go.
    pub(crate) fn rest_of_scroll(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
    ) -> LayoutVector2D {
        match self.kind_of_scroll(target) {
            Some(Kind::Smooth { to, .. }) => to - vector_of(target, cx),
            _ => LayoutVector2D::zero(),
        }
    }

    pub(crate) fn forget_scroll(&self, target: &EventTarget) {
        self.ongoing_scrolls()
            .borrow_mut()
            .retain(|scroll| &*scroll.target != target);
    }

    fn set_scroll(&self, target: &EventTarget, kind: Kind) {
        self.forget_scroll(target);
        self.ongoing_scrolls().borrow_mut().push(OngoingScroll {
            target: Dom::from_ref(target),
            kind,
        });
    }

    /// Starts a smooth scroll, if this is one, which the next frames go on with. `associated` is the
    /// element whose style counts. Returns whether it did.
    pub(crate) fn start_smooth_scroll(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        associated: Option<&Element>,
        to: LayoutVector2D,
        behavior: ScrollBehavior,
    ) -> bool {
        // A page can ask for the same scroll again and again while it goes on.
        if let Some(Kind::Smooth { to: before, .. }) = self.kind_of_scroll(target) &&
            behavior != ScrollBehavior::Instant &&
            (before - to).length() < 1.
        {
            self.note_started_scroll(target);
            return true;
        }
        self.settle_awaited_scrolls(cx, target, true);
        self.forget_scroll(target);
        let is_smooth = match behavior {
            ScrollBehavior::Smooth => true,
            ScrollBehavior::Instant => false,
            ScrollBehavior::Auto => associated
                .and_then(|element| element.style(cx))
                .is_some_and(|style| {
                    style.get_box().scroll_behavior == ComputedScrollBehavior::Smooth
                }),
        };
        // Nobody sees the frames in between, or an agent waits for the last one.
        if !is_smooth || self.window().throttled() || is_agent_waiting() {
            return false;
        }
        let from = vector_of(target, cx);
        let distance = (to - from).length();
        if distance < 1. {
            return false;
        }
        self.set_scroll(
            target,
            Kind::Smooth {
                from,
                to,
                started: Instant::now(),
                takes: (SHORTEST + Duration::from_secs_f32(distance / 4000.)).min(LONGEST),
            },
        );
        self.note_started_scroll(target);
        true
    }

    fn note_started_scroll(&self, target: &EventTarget) {
        if let Some(started) = &mut *self.started_scrolls().borrow_mut() {
            started.push(Dom::from_ref(target));
        }
    }

    /// Calls `scroll` and returns the promise for the smooth scrolls that it starts.
    pub(crate) fn promise_of_scrolls(
        &self,
        cx: &mut JSContext,
        scroll: impl FnOnce(&mut JSContext),
    ) -> RootedPromise {
        *self.started_scrolls().borrow_mut() = Some(Vec::new());
        scroll(cx);
        let targets = self
            .started_scrolls()
            .borrow_mut()
            .take()
            .unwrap_or_default();
        if targets.is_empty() {
            let result = ScrollResult { interrupted: false };
            return Promise::new_resolved(cx, &self.global(), result);
        }
        let promise = Promise::new(cx, &self.global());
        self.awaited_scrolls().borrow_mut().push(AwaitedScrolls {
            promise: promise.to_traced(),
            targets,
        });
        promise
    }

    /// A smooth scroll of this box has come to its end or is replaced by another one.
    fn settle_awaited_scrolls(&self, cx: &mut JSContext, target: &EventTarget, interrupted: bool) {
        if self.awaited_scrolls().borrow().is_empty() {
            return;
        }
        let mut promises = Vec::new();
        self.awaited_scrolls().borrow_mut().retain_mut(|awaited| {
            let count = awaited.targets.len();
            awaited.targets.retain(|scrolled| &**scrolled != target);
            let is_settled =
                awaited.targets.len() != count && (interrupted || awaited.targets.is_empty());
            if is_settled {
                promises.push(awaited.promise.root(cx));
            }
            !is_settled
        });
        for promise in promises {
            promise.resolve_native(cx, &ScrollResult { interrupted });
        }
    }

    /// The user has moved this box, which was at `from` until now.
    pub(crate) fn note_scroll_by_hand(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        from: LayoutVector2D,
    ) {
        self.settle_awaited_scrolls(cx, target, true);
        let first = self
            .ongoing_scrolls()
            .borrow()
            .iter()
            .find(|scroll| &*scroll.target == target)
            .and_then(|scroll| match scroll.kind {
                Kind::ByHand { from, .. } => Some(from),
                Kind::Smooth { .. } => None,
            });
        self.set_scroll(
            target,
            Kind::ByHand {
                from: first.unwrap_or(from),
                moved: Instant::now(),
            },
        );
    }

    /// When the next step of the ongoing scrolls is due.
    pub(crate) fn time_until_next_scroll_step(&self) -> Option<Duration> {
        self.ongoing_scrolls()
            .borrow()
            .iter()
            .map(|scroll| match scroll.kind {
                Kind::Smooth { .. } => Duration::ZERO,
                Kind::ByHand { moved, .. } => REST.saturating_sub(moved.elapsed()),
            })
            .min()
    }

    /// Moves what scrolls smoothly, and ends what has come to rest.
    pub(crate) fn go_on_with_scrolls(&self, cx: &mut JSContext) {
        if self.ongoing_scrolls().borrow().is_empty() {
            return;
        }
        let scrolls: Vec<_> = self
            .ongoing_scrolls()
            .borrow()
            .iter()
            .map(|scroll| (scroll.target.as_rooted(), scroll.kind))
            .collect();
        for (target, kind) in scrolls {
            match kind {
                Kind::Smooth {
                    from,
                    to,
                    started,
                    takes,
                } => {
                    let share = started.elapsed().as_secs_f32() / takes.as_secs_f32();
                    let is_last = share >= 1. || self.window().throttled();
                    let position = match is_last {
                        true => to,
                        false => from + (to - from) * eased(share),
                    };
                    if is_last {
                        self.forget_scroll(&target);
                    }
                    self.window()
                        .scroll_at_once(cx, position, target.downcast::<Element>());
                    if is_last {
                        // Also if the last step was too small to count.
                        self.add_scroll_end(&target);
                        self.settle_awaited_scrolls(cx, &target, false);
                    }
                },
                Kind::ByHand { from, moved } => {
                    if moved.elapsed() < REST || self.event_handler().is_touched() {
                        self.note_coming_snap_targets(cx, &target, from);
                        continue;
                    }
                    self.forget_scroll(&target);
                    if !self.snap_after_scroll_by_hand(cx, &target, from) {
                        self.add_scroll_end(&target);
                    }
                },
            }
        }
    }

    /// Something may have moved that a box rests at.
    pub(crate) fn note_layout_for_snapping(&self) {
        if !self.snapped_boxes().borrow().is_empty() ||
            !self.new_snap_containers().borrow().is_empty()
        {
            self.layout_moved_snapped_boxes().set(true);
        }
    }

    pub(crate) fn note_new_snap_container(&self, target: &EventTarget) {
        let mut containers = self.new_snap_containers().borrow_mut();
        if !containers.iter().any(|container| &**container == target) {
            containers.push(Dom::from_ref(target));
        }
    }

    /// Snaps the boxes that are new. Returns whether one of them has moved.
    fn snap_new_containers(&self, cx: &mut JSContext) -> bool {
        let containers: Vec<_> = self
            .new_snap_containers()
            .borrow_mut()
            .drain(..)
            .map(|container| container.as_rooted())
            .collect();
        let mut has_moved = false;
        for target in containers {
            if self.is_scrolling(&target) {
                continue;
            }
            let Some(scrolling_box) = self.scrolling_box_of(cx, &target) else {
                continue;
            };
            let is_known =
                (self.snapped_boxes().borrow().iter()).any(|snapped| &*snapped.target == &*target);
            let position = vector_of(&target, cx);
            let to = scrolling_box.snapped(cx, position, position, ScrollIntention::Position);
            if (to - position).length() >= NOTHING {
                self.window()
                    .scroll_at_once(cx, to, target.downcast::<Element>());
                has_moved = true;
                continue;
            }
            // Most boxes stay where they are, at the start. Nothing has to be done for them after
            // each layout.
            if !is_known && position.length() < NOTHING {
                self.forget_snapped(&target);
                // What it will snap to may not be there yet.
                if self.ReadyState() == DocumentReadyState::Loading {
                    self.note_new_snap_container(&target);
                }
            }
        }
        has_moved
    }

    /// Moves the boxes that rest at a snap position along with what they are aligned with, after the
    /// layout may have changed. Returns whether one of them has moved.
    pub(crate) fn snap_again(&self, cx: &mut JSContext) -> bool {
        if !self.layout_moved_snapped_boxes().replace(false) {
            return false;
        }
        let mut has_moved = self.snap_new_containers(cx);
        let snapped: Vec<_> = self
            .snapped_boxes()
            .borrow()
            .iter()
            .map(|snapped| {
                (
                    snapped.target.as_rooted(),
                    snapped.aligned_with.rooted(),
                    snapped.position,
                )
            })
            .collect();
        for (target, aligned_with, before) in snapped {
            if self.is_scrolling(&target) {
                continue;
            }
            let Some(scrolling_box) = self.scrolling_box_of(cx, &target) else {
                self.forget_snapped(&target);
                continue;
            };
            let position = vector_of(&target, cx);
            let to = scrolling_box.snapped_again(cx, position, before, aligned_with);
            if (to - position).length() >= NOTHING {
                self.window()
                    .scroll_at_once(cx, to, target.downcast::<Element>());
                has_moved = true;
            }
        }
        // The layouts for this have changed nothing.
        self.layout_moved_snapped_boxes().set(false);
        has_moved
    }

    fn forget_snapped(&self, target: &EventTarget) {
        self.snapped_boxes()
            .borrow_mut()
            .retain(|snapped| &*snapped.target != target);
    }

    /// For `scrollsnapchanging` while the user scrolls. Hardly any page listens to it.
    fn note_coming_snap_targets(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        from: LayoutVector2D,
    ) {
        let name = Atom::from("scrollsnapchanging");
        let is_heard = target.has_listeners_for(&name) ||
            (target.is::<Document>() &&
                self.window()
                    .upcast::<EventTarget>()
                    .has_listeners_for(&name));
        if !is_heard {
            return;
        }
        if let Some(scrolling_box) = self.scrolling_box_of(cx, target) {
            let position = vector_of(target, cx);
            scrolling_box.note_coming(cx, from, position, intention_of(from, position));
        }
    }

    /// Whether there are `scrollsnapchanging` or `scrollsnapchange` events to come.
    pub(crate) fn has_snap_events(&self) -> bool {
        self.snapped_boxes().borrow().iter().any(|snapped| {
            snapped.coming != snapped.told_changing ||
                (snapped.aligned_with != snapped.told_change &&
                    !self.is_scrolling(&snapped.target))
        })
    }

    /// Fires the events for the boxes that have other snap targets than before.
    /// <https://drafts.csswg.org/css-scroll-snap-2/#snap-events>
    pub(crate) fn fire_snap_events(&self, cx: &mut JSContext) {
        if self.snapped_boxes().borrow().is_empty() {
            return;
        }
        let mut events = Vec::new();
        let scrolling: Vec<bool> = self
            .snapped_boxes()
            .borrow()
            .iter()
            .map(|snapped| self.is_scrolling(&snapped.target))
            .collect();
        for (snapped, is_scrolling) in self.snapped_boxes().borrow_mut().iter_mut().zip(scrolling) {
            if snapped.coming != snapped.told_changing {
                snapped.told_changing = snapped.coming.clone();
                events.push((
                    snapped.target.as_rooted(),
                    "scrollsnapchanging",
                    snapped.coming.rooted(),
                    snapped.is_horizontal,
                ));
            }
            if !is_scrolling && snapped.aligned_with != snapped.told_change {
                snapped.told_change = snapped.aligned_with.clone();
                events.push((
                    snapped.target.as_rooted(),
                    "scrollsnapchange",
                    snapped.aligned_with.rooted(),
                    snapped.is_horizontal,
                ));
            }
        }
        for (target, name, (x, y), is_horizontal) in events {
            // What is in a shadow tree is not given away.
            let seen = |element: Option<DomRoot<Element>>| {
                let seen = element?.upcast::<EventTarget>().retarget(&target);
                seen.downcast::<Node>().map(DomRoot::from_ref)
            };
            let (x, y) = (seen(x), seen(y));
            let (block, inline) = match is_horizontal {
                true => (y, x),
                false => (x, y),
            };
            let event = SnapEvent::new(
                cx,
                self.window(),
                None,
                Atom::from(name),
                target.is::<Document>(),
                false,
                block.as_deref(),
                inline.as_deref(),
            );
            event.upcast::<Event>().fire(cx, &target);
        }
    }

    /// Queues the events about `content-visibility: auto`.
    /// <https://drafts.csswg.org/css-contain-2/#content-visibility-auto-state-change>
    #[expect(unsafe_code)]
    pub(crate) fn tell_of_skipped_contents(&self) {
        let changes = self.window().layout().take_skipping_changes();
        for (node, skipped) in changes {
            // SAFETY: This is called right after a reflow, and these are elements that it has met.
            let node = unsafe { from_untrusted_node_address(node) };
            let Some(element) = node.downcast::<Element>() else {
                continue;
            };
            let element = Trusted::new(element);
            self.owner_global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(content_visibility_auto_state_change: move |cx| {
                    let element = element.root();
                    if !element.is_connected() {
                        return;
                    }
                    let event = ContentVisibilityAutoStateChangeEvent::new(
                        cx,
                        &element.owner_window(),
                        None,
                        Atom::from("contentvisibilityautostatechange"),
                        true,
                        false,
                        skipped,
                    );
                    event.upcast::<Event>().fire(cx, element.upcast());
                }));
        }
    }

    fn scrolling_box_of(&self, cx: &mut JSContext, target: &EventTarget) -> Option<ScrollingBox> {
        match target.downcast::<Element>() {
            Some(element) => element.scrolling_box(cx, ScrollContainerQueryFlags::Inclusive),
            None => self.viewport_scrolling_box(cx, ScrollContainerQueryFlags::Inclusive),
        }
        .filter(|found| found.event_target() == target)
    }

    /// Returns whether the box goes on to a snap position.
    fn snap_after_scroll_by_hand(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        from: LayoutVector2D,
    ) -> bool {
        let Some(scrolling_box) = self.scrolling_box_of(cx, target) else {
            return false;
        };
        let position = vector_of(target, cx);
        let to = scrolling_box.snapped(cx, from, position, intention_of(from, position));
        (to - position).length() >= NOTHING &&
            self.start_smooth_scroll(cx, target, None, to, ScrollBehavior::Smooth)
    }
}

/// One of the two directions in which a box scrolls. All positions are those of the box's content.
#[derive(Clone, Copy, Debug)]
struct Axis {
    /// Where the box was.
    from: f32,
    wanted: f32,
    lowest: f32,
    highest: f32,
    /// The size of the box.
    size: f32,
    /// `scroll-padding` at the lower and at the higher end.
    padding: (f32, f32),
}

/// What a box can snap to, in one direction.
#[derive(Clone, Copy, Debug)]
struct Area {
    start: f32,
    end: f32,
    /// None if it does not count in this direction, but in the other.
    align: Option<Align>,
    has_to_stop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Align {
    Start,
    Center,
    End,
}

/// An element with a `scroll-snap-align`.
struct SnapArea {
    element: DomRoot<Element>,
    x: Area,
    y: Area,
}

impl Axis {
    fn has_at(&self, area: &Area, position: f32) -> bool {
        self.nearest_position_of(area, position)
            .is_some_and(|found| (found - position).abs() < NOTHING)
    }

    fn position_of(&self, area: &Area) -> Option<f32> {
        let (start, end) = (self.padding.0, self.size - self.padding.1);
        let position = match area.align? {
            Align::Start => area.start - start,
            Align::Center => (area.start + area.end - start - end) / 2.,
            Align::End => area.end - end,
        };
        // Lengths in the layout are 60ths of a pixel, so that a script could find 999.99 for 1000.
        let whole = position.round();
        let position = if (position - whole).abs() < 0.05 {
            whole
        } else {
            position
        };
        Some(position.clamp(self.lowest, self.highest))
    }

    /// An area that is larger than the box can also be shown from any place between its two ends.
    fn nearest_position_of(&self, area: &Area, wanted: f32) -> Option<f32> {
        let aligned = self.position_of(area)?;
        let (first, last) = (
            area.start - self.padding.0,
            area.end - self.size + self.padding.1,
        );
        if last - first < NOTHING {
            return Some(aligned);
        }
        Some(wanted.max(first).min(last).clamp(self.lowest, self.highest))
    }

    fn is_visible_at(&self, area: &Area, position: f32) -> bool {
        // An empty area at the edge can be seen, what only touches the edge can't.
        (area.end > position && area.start < position + self.size) ||
            (area.start == area.end && (position..=position + self.size).contains(&area.start))
    }

    /// Whether the area is larger than the box and fills it, so that any place in it is good.
    fn is_filled_by(&self, area: &Area) -> bool {
        area.align.is_some() &&
            area.end - area.start > self.size - self.padding.0 - self.padding.1 &&
            area.start <= self.wanted + self.padding.0 + NOTHING &&
            area.end >= self.wanted + self.size - self.padding.1 - NOTHING
    }

    fn snapped<'a>(
        &self,
        areas: impl Iterator<Item = &'a Area> + Clone,
        strictness: ScrollSnapStrictness,
        intention: ScrollIntention,
    ) -> f32 {
        let way = self.wanted - self.from;
        let is_ahead = |position: f32| (position - self.from) * way.signum() >= NOTHING;
        let has_direction = intention == ScrollIntention::Direction && way.abs() >= NOTHING;
        let nearest = |to: f32, only_ahead: bool, only_stops: bool| {
            areas
                .clone()
                .filter(|area| !only_stops || area.has_to_stop)
                .filter_map(|area| self.nearest_position_of(area, to))
                .filter(|position| !only_ahead || is_ahead(*position))
                .min_by(|a, b| {
                    let order = (a - to).abs().total_cmp(&(b - to).abs());
                    order.then(a.total_cmp(b))
                })
        };
        let mut found = match areas.clone().any(|area| self.is_filled_by(area)) {
            true => Some(self.wanted),
            false => nearest(self.wanted, has_direction, false)
                .or_else(|| nearest(self.wanted, false, false)),
        };
        if has_direction &&
            let Some(stop) = nearest(self.from, true, true) &&
            found.is_none_or(|found| (found - stop) * way.signum() > 0.)
        {
            found = Some(stop);
        }
        match found {
            Some(found)
                if strictness == ScrollSnapStrictness::Mandatory ||
                    (found - self.wanted).abs() <= self.size / 3. =>
            {
                found
            },
            _ => self.wanted,
        }
    }
}

/// Which of the areas that are aligned the box follows when the layout changes: the one with the focus,
/// or the target of the address, or the innermost, or one that is aligned in both directions, or the
/// first in the page. <https://drafts.csswg.org/css-scroll-snap-2/#snap-target-selection>
fn first_target(
    areas: &[SnapArea],
    is_aligned: &dyn Fn(&SnapArea) -> bool,
    is_aligned_across: &dyn Fn(&SnapArea) -> bool,
    focused: Option<&Element>,
    targeted: Option<&Element>,
) -> Option<DomRoot<Element>> {
    let contains = |area: &SnapArea, element: Option<&Element>| {
        element.is_some_and(|element| {
            let node = area.element.upcast::<Node>();
            node.is_shadow_including_inclusive_ancestor_of(element.upcast())
        })
    };
    // The areas are in the order of the page, so that the last ones can be around the next one.
    let mut around: Vec<&SnapArea> = Vec::new();
    areas
        .iter()
        .filter(|area| is_aligned(area))
        .map(|area| {
            while let Some(last) = around.last() &&
                !contains(last, Some(&area.element))
            {
                around.pop();
            }
            around.push(area);
            (area, around.len())
        })
        .min_by_key(|(area, depth)| {
            (
                !contains(area, focused),
                !contains(area, targeted),
                Reverse(*depth),
                !is_aligned_across(area),
            )
        })
        .map(|(area, _)| area.element.clone())
}

impl ScrollingBox {
    pub(crate) fn event_target(&self) -> &EventTarget {
        match self.target() {
            ScrollingBoxSource::Element(element) => element.upcast(),
            ScrollingBoxSource::Viewport(document) => document.upcast(),
        }
    }

    /// The element whose style counts for this box.
    fn associated_element(&self) -> Option<DomRoot<Element>> {
        match self.target() {
            ScrollingBoxSource::Element(element) => Some(element.clone()),
            ScrollingBoxSource::Viewport(document) => document.GetDocumentElement(),
        }
    }

    /// `scroll-padding` at the top, right, bottom and left, in CSS pixels.
    pub(crate) fn scroll_padding(&self, cx: &mut JSContext) -> [f32; 4] {
        let Some(style) = self
            .associated_element()
            .and_then(|element| element.style(cx))
        else {
            return [0.; 4];
        };
        let size = self.size(cx);
        let used = |value: &NonNegativeLengthPercentageOrAuto, basis: f32| match value {
            NonNegativeLengthPercentageOrAuto::Auto => 0.,
            NonNegativeLengthPercentageOrAuto::LengthPercentage(value) => {
                value.0.to_used_value(Au::from_f32_px(basis)).to_f32_px()
            },
        };
        let padding = style.get_padding();
        [
            used(&padding.scroll_padding_top, size.height),
            used(&padding.scroll_padding_right, size.width),
            used(&padding.scroll_padding_bottom, size.height),
            used(&padding.scroll_padding_left, size.width),
        ]
    }

    /// How this box snaps, and which positions it can have, horizontally and vertically. None if it
    /// does not snap.
    fn snap_axes(
        &self,
        cx: &mut JSContext,
        root: &Element,
        from: LayoutVector2D,
        wanted: LayoutVector2D,
    ) -> Option<(ScrollSnapStrictness, (bool, bool), Axis, Axis)> {
        let snap = root.style(cx)?.get_box().scroll_snap_type;
        if snap.strictness == ScrollSnapStrictness::None {
            return None;
        }
        let is_horizontal = self.writing_mode().is_horizontal();
        let snaps = match snap.axis {
            ScrollSnapAxis::X => (true, false),
            ScrollSnapAxis::Y => (false, true),
            ScrollSnapAxis::Block => (!is_horizontal, is_horizontal),
            ScrollSnapAxis::Inline => (is_horizontal, !is_horizontal),
            ScrollSnapAxis::Both => (true, true),
        };

        let node = match self.target() {
            ScrollingBoxSource::Element(element) => Some(element.upcast::<Node>()),
            ScrollingBoxSource::Viewport(_) => None,
        };
        let content = root.owner_window().scrolling_area_query(cx, node).to_f32();
        let size = self.size(cx);
        let [top, right, bottom, left] = self.scroll_padding(cx);
        let x = Axis {
            from: from.x,
            wanted: wanted.x,
            lowest: content.min_x().min(0.),
            highest: (content.max_x() - size.width).max(0.),
            size: size.width,
            padding: (left, right),
        };
        let y = Axis {
            from: from.y,
            wanted: wanted.y,
            lowest: content.min_y().min(0.),
            highest: (content.max_y() - size.height).max(0.),
            size: size.height,
            padding: (top, bottom),
        };
        Some((snap.strictness, snaps, x, y))
    }

    /// Where the box comes to rest when it is to go to `wanted`.
    /// <https://drafts.csswg.org/css-scroll-snap-1/#choosing>
    pub(crate) fn snapped(
        &self,
        cx: &mut JSContext,
        from: LayoutVector2D,
        wanted: LayoutVector2D,
        intention: ScrollIntention,
    ) -> LayoutVector2D {
        let Some(root) = self.associated_element() else {
            return wanted;
        };
        let document = root.owner_document();
        let Some((to, targets, before)) = self.choose(cx, &root, from, wanted, intention) else {
            self.note_no_snapping(&document);
            return wanted;
        };
        self.update_snapped(&document, before, |snapped| {
            snapped.aligned_with = SnapTargets::new(&targets);
            snapped.coming = snapped.aligned_with.clone();
            snapped.position = to;
        });
        to
    }

    /// Like [`Self::snapped`], while the user scrolls.
    fn note_coming(
        &self,
        cx: &mut JSContext,
        from: LayoutVector2D,
        wanted: LayoutVector2D,
        intention: ScrollIntention,
    ) {
        let Some(root) = self.associated_element() else {
            return;
        };
        if let Some((_, targets, before)) = self.choose(cx, &root, from, wanted, intention) {
            self.update_snapped(&root.owner_document(), before, |snapped| {
                snapped.coming = SnapTargets::new(&targets);
            });
        }
    }

    /// The box does not snap now. It may again later, and what listens to snap events has to know.
    fn note_no_snapping(&self, document: &Document) {
        let nothing = SnapTargets::default();
        document.snapped_boxes().borrow_mut().retain_mut(|snapped| {
            if &*snapped.target != self.event_target() {
                return true;
            }
            snapped.aligned_with = Default::default();
            snapped.coming = Default::default();
            snapped.told_change != nothing || snapped.told_changing != nothing
        });
    }

    /// `before` is what the box was aligned with if it has not been snapped before.
    fn update_snapped(
        &self,
        document: &Document,
        before: RootedSnapTargets,
        update: impl FnOnce(&mut SnappedBox),
    ) {
        let mut boxes = document.snapped_boxes().borrow_mut();
        let index = boxes
            .iter()
            .position(|snapped| &*snapped.target == self.event_target());
        let index = index.unwrap_or_else(|| {
            boxes.push(SnappedBox {
                target: Dom::from_ref(self.event_target()),
                aligned_with: SnapTargets::new(&before),
                position: Default::default(),
                coming: SnapTargets::new(&before),
                told_changing: SnapTargets::new(&before),
                told_change: SnapTargets::new(&before),
                is_horizontal: true,
            });
            boxes.len() - 1
        });
        let snapped = &mut boxes[index];
        snapped.is_horizontal = self.writing_mode().is_horizontal();
        update(snapped);
    }

    /// The position to rest at, what the box is aligned with there, and what it is aligned with at
    /// `from`. None if it does not snap.
    fn choose(
        &self,
        cx: &mut JSContext,
        root: &Element,
        from: LayoutVector2D,
        wanted: LayoutVector2D,
        intention: ScrollIntention,
    ) -> Option<(LayoutVector2D, RootedSnapTargets, RootedSnapTargets)> {
        let (strictness, (snaps_x, snaps_y), x, y) = self.snap_axes(cx, root, from, wanted)?;
        let areas = self.snap_areas(cx, root);
        if areas.is_empty() {
            return None;
        }
        // Adding 0 makes 0 of -0, which a script could tell apart.
        let snapped_x = |y_position: f32| {
            let visible: Vec<_> = (areas.iter())
                .filter(|area| y.is_visible_at(&area.y, y_position))
                .map(|area| &area.x)
                .collect();
            (snaps_x && !visible.is_empty())
                .then(|| x.snapped(visible.iter().copied(), strictness, intention) + 0.)
        };
        let snapped_y = |x_position: f32| {
            let visible: Vec<_> = (areas.iter())
                .filter(|area| x.is_visible_at(&area.x, x_position))
                .map(|area| &area.y)
                .collect();
            (snaps_y && !visible.is_empty())
                .then(|| y.snapped(visible.iter().copied(), strictness, intention) + 0.)
        };
        // If nothing is visible at `wanted`, what becomes visible in the other direction counts.
        let (to_x, to_y) = (snapped_x(wanted.y), snapped_y(wanted.x));
        let to = LayoutVector2D::new(
            to_x.or_else(|| snapped_x(to_y?)).unwrap_or(wanted.x + 0.),
            to_y.or_else(|| snapped_y(to_x?)).unwrap_or(wanted.y + 0.),
        );

        let document = root.owner_document();
        let focused = document.GetActiveElement();
        let targeted = document.target_element();
        let is_known = document
            .snapped_boxes()
            .borrow()
            .iter()
            .any(|snapped| &*snapped.target == self.event_target());
        let targets_at = |position: LayoutVector2D| {
            let in_x = |area: &SnapArea| {
                snaps_x && x.has_at(&area.x, position.x) && y.is_visible_at(&area.y, position.y)
            };
            let in_y = |area: &SnapArea| {
                snaps_y && y.has_at(&area.y, position.y) && x.is_visible_at(&area.x, position.x)
            };
            (
                first_target(
                    &areas,
                    &in_x,
                    &in_y,
                    focused.as_deref(),
                    targeted.as_deref(),
                ),
                first_target(
                    &areas,
                    &in_y,
                    &in_x,
                    focused.as_deref(),
                    targeted.as_deref(),
                ),
            )
        };
        let before = match is_known {
            true => (None, None),
            false => targets_at(from),
        };
        Some((to, targets_at(to), before))
    }

    /// Where a box is to go that rested at `before`, aligned with these elements.
    fn snapped_again(
        &self,
        cx: &mut JSContext,
        position: LayoutVector2D,
        before: LayoutVector2D,
        aligned_with: RootedSnapTargets,
    ) -> LayoutVector2D {
        let Some(root) = self.associated_element() else {
            return position;
        };
        let document = root.owner_document();
        let Some((strictness, (snaps_x, snaps_y), x, y)) =
            self.snap_axes(cx, &root, position, position)
        else {
            self.note_no_snapping(&document);
            return position;
        };
        // The box may only have been moved because its content became smaller.
        let is_there = |axis: &Axis, before: f32| {
            (axis.from - before.clamp(axis.lowest, axis.highest)).abs() < 1.
        };
        let shift = self.shift_of_areas(cx);
        let mut again = |element: &Option<DomRoot<Element>>| {
            let element = element.as_ref()?;
            self.contains_area(cx, element)
                .then(|| self.snap_area(element, shift))
                .flatten()
        };
        let to_x =
            again(&aligned_with.0).and_then(|area| x.nearest_position_of(&area.x, position.x));
        let to_y =
            again(&aligned_with.1).and_then(|area| y.nearest_position_of(&area.y, position.y));
        // Without an element to follow, or if that is gone, another one takes its place.
        let is_lost = |snaps: bool, element: &Option<DomRoot<Element>>, to: Option<f32>| match snaps
        {
            true => {
                to.is_none() && (element.is_some() || strictness == ScrollSnapStrictness::Mandatory)
            },
            false => element.is_some(),
        };
        if !is_there(&x, before.x) ||
            !is_there(&y, before.y) ||
            is_lost(snaps_x, &aligned_with.0, to_x) ||
            is_lost(snaps_y, &aligned_with.1, to_y)
        {
            return self.snapped(cx, position, position, ScrollIntention::Position);
        }
        let to = LayoutVector2D::new(
            to_x.filter(|_| snaps_x).unwrap_or(position.x),
            to_y.filter(|_| snaps_y).unwrap_or(position.y),
        );
        self.update_snapped(&document, (None, None), |snapped| snapped.position = to);
        to
    }

    /// The boxes inside this one that have a `scroll-snap-align`.
    fn snap_areas(&self, cx: &mut JSContext, root: &Element) -> Vec<SnapArea> {
        let shift = self.shift_of_areas(cx);
        let mut elements = Vec::new();
        // The layout is up to date after the query above.
        let mut nodes = root
            .upcast::<Node>()
            .traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::Yes);
        nodes.next();
        while let Some(node) = nodes.peek() {
            let Some(element) = node.downcast::<Element>() else {
                nodes.next();
                continue;
            };
            let Some(style) = element.style_without_reflow() else {
                // Not rendered.
                nodes.next_skipping_children();
                continue;
            };
            let align = style.get_box().scroll_snap_align;
            if align.block != ScrollSnapAlignKeyword::None ||
                align.inline != ScrollSnapAlignKeyword::None
            {
                elements.push(DomRoot::from_ref(element));
            }
            nodes.next();
        }
        drop(nodes);
        elements
            .into_iter()
            .filter(|element| self.contains_area(cx, element))
            .filter_map(|element| self.snap_area(&element, shift))
            .collect()
    }

    /// Whether this is the nearest box around the element that scrolls. What is positioned
    /// absolutely can belong to one further out than its parent does.
    fn contains_area(&self, cx: &mut JSContext, element: &Element) -> bool {
        element
            .scrolling_box(cx, ScrollContainerQueryFlags::empty())
            .is_some_and(|found| found.event_target() == self.event_target())
    }

    /// From positions in the window to those in the content of this box.
    fn shift_of_areas(&self, cx: &mut JSContext) -> LayoutVector2D {
        let position = self.scroll_position(cx);
        let origin = match self.target() {
            ScrollingBoxSource::Viewport(_) => Default::default(),
            ScrollingBoxSource::Element(element) => {
                let padding_box = element.upcast::<Node>().padding_box(cx);
                padding_box.unwrap_or_default().origin
            },
        };
        LayoutVector2D::new(
            position.x - origin.x.to_f32_px(),
            position.y - origin.y.to_f32_px(),
        )
    }

    fn snap_area(&self, element: &Element, shift: LayoutVector2D) -> Option<SnapArea> {
        let style = element.style_without_reflow()?;
        let style_of_box = style.get_box();
        let align = style_of_box.scroll_snap_align;
        if align.block == ScrollSnapAlignKeyword::None &&
            align.inline == ScrollSnapAlignKeyword::None
        {
            return None;
        }
        let border_box = element.upcast::<Node>().border_box_without_reflow()?;
        let physical = |keyword, is_flipped| match (keyword, is_flipped) {
            (ScrollSnapAlignKeyword::None, _) => None,
            (ScrollSnapAlignKeyword::Center, _) => Some(Align::Center),
            (ScrollSnapAlignKeyword::Start, false) | (ScrollSnapAlignKeyword::End, true) => {
                Some(Align::Start)
            },
            (ScrollSnapAlignKeyword::Start, true) | (ScrollSnapAlignKeyword::End, false) => {
                Some(Align::End)
            },
        };
        let writing_mode = self.writing_mode();
        let inline = physical(
            align.inline,
            writing_mode.intersects(WritingMode::INLINE_REVERSED),
        );
        let block = physical(align.block, writing_mode.is_vertical_rl());
        let (align_x, align_y) = match writing_mode.is_horizontal() {
            true => (inline, block),
            false => (block, inline),
        };
        let margin = style.get_margin();
        let has_to_stop = style_of_box.scroll_snap_stop == ScrollSnapStop::Always;
        Some(SnapArea {
            element: DomRoot::from_ref(element),
            x: Area {
                start: border_box.min_x().to_f32_px() + shift.x - margin.scroll_margin_left.px(),
                end: border_box.max_x().to_f32_px() + shift.x + margin.scroll_margin_right.px(),
                align: align_x,
                has_to_stop,
            },
            y: Area {
                start: border_box.min_y().to_f32_px() + shift.y - margin.scroll_margin_top.px(),
                end: border_box.max_y().to_f32_px() + shift.y + margin.scroll_margin_bottom.px(),
                align: align_y,
                has_to_stop,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(from: f32, wanted: f32) -> Axis {
        Axis {
            from,
            wanted,
            lowest: 0.,
            highest: 1000.,
            size: 100.,
            padding: (0., 0.),
        }
    }

    fn areas(stop: bool) -> Vec<Area> {
        (0..11)
            .map(|index| Area {
                start: index as f32 * 100.,
                end: index as f32 * 100. + 100.,
                align: Some(Align::Start),
                has_to_stop: stop,
            })
            .collect()
    }

    #[test]
    fn goes_to_the_nearest_or_onward() {
        use ScrollIntention::{Direction, Position};
        use ScrollSnapStrictness::{Mandatory, Proximity};
        let snapped = |from, wanted, strictness, intention, stop| {
            axis(from, wanted).snapped(areas(stop).iter(), strictness, intention)
        };
        assert_eq!(snapped(0., 30., Mandatory, Position, false), 0.);
        assert_eq!(snapped(0., 30., Mandatory, Direction, false), 100.);
        assert_eq!(snapped(500., 470., Mandatory, Direction, false), 400.);
        assert_eq!(snapped(0., 350., Mandatory, Direction, true), 100.);
        assert_eq!(snapped(0., 340., Mandatory, Position, true), 300.);
        assert_eq!(snapped(0., 350., Proximity, Position, false), 350.);
        assert_eq!(snapped(0., 320., Proximity, Position, false), 300.);
    }

    #[test]
    fn large_areas_can_be_read_to_their_end() {
        let large = Area {
            start: 100.,
            end: 600.,
            align: Some(Align::Start),
            has_to_stop: false,
        };
        let snapped = axis(100., 330.).snapped(
            [large].iter(),
            ScrollSnapStrictness::Mandatory,
            ScrollIntention::Direction,
        );
        assert_eq!(snapped, 330.);
    }
}
