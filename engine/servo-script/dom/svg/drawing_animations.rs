/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: moves the parts of drawings that `<animate>`, `<set>`, `<animateTransform>` and
//! `<animateMotion>` move. For each frame, this asks all of them for their values, puts those
//! together for each element, and tells the elements.

use std::cell::Cell;

use js::context::JSContext;
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use stylo_atoms::Atom;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::eventtarget::EventTarget;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::smil;
use crate::dom::svg::svganimationelement::{MOTION, News, SVGAnimationElement, Sample};
use crate::dom::svg::svgelement::{SVGElement, SVGValues};
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::window::Window;

/// How often animations that follow each other are gone through for one frame. The rest comes with
/// the next one, so that a circle without any length cannot stop the page.
const MAX_ROUNDS: usize = 100;

/// The animations in the drawings of a document.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct DrawingAnimations {
    /// In the order of the document, if not `is_unsorted`.
    elements: DomRefCell<Vec<Dom<SVGAnimationElement>>>,
    is_unsorted: Cell<bool>,
    /// The elements that have been changed.
    changed: DomRefCell<Vec<Dom<SVGElement>>>,
    /// The names of the events that animations wait for, if they are known.
    events: DomRefCell<Option<FxHashSet<String>>>,
    needs_ticks: Cell<bool>,
    /// What scripts hear of with the next frame, after a jump in time.
    pending_news: DomRefCell<Vec<(Dom<SVGAnimationElement>, News)>>,
}

impl DrawingAnimations {
    pub(crate) fn clear(&self) {
        self.elements.borrow_mut().clear();
        self.changed.borrow_mut().clear();
        self.pending_news.borrow_mut().clear();
        self.needs_ticks.set(false);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.elements.borrow().is_empty() && self.changed.borrow().is_empty()
    }

    pub(crate) fn needs_ticks(&self) -> bool {
        self.needs_ticks.get()
    }

    pub(crate) fn add(&self, element: &SVGAnimationElement) {
        self.elements.borrow_mut().push(Dom::from_ref(element));
        self.is_unsorted.set(true);
        self.forget_events();
    }

    pub(crate) fn remove(&self, element: &SVGAnimationElement) {
        self.elements
            .borrow_mut()
            .retain(|other| **other != *element);
        self.forget_events();
    }

    /// Finds out again which events matter.
    pub(crate) fn forget_events(&self) {
        *self.events.borrow_mut() = None;
    }

    /// Lets the next frame look at everything again.
    pub(crate) fn wake(&self, window: &Window) {
        self.needs_ticks.set(true);
        window
            .Document()
            .animation_manager()
            .expect_running_animations(window);
    }

    /// Lets a drawing jump to the time that its clock shows now. Scripts hear only of the
    /// difference to before, and not of all that was skipped.
    pub(crate) fn seek(&self, cx: &mut JSContext, svg: &SVGSVGElement) {
        let elements: Vec<_> = self
            .elements
            .borrow()
            .iter()
            .filter(|element| element.drawing().is_some_and(|drawing| *drawing == *svg))
            .map(|element| (element.as_rooted(), element.has_begun()))
            .collect();
        for (element, _) in &elements {
            element.rewind();
        }
        self.update(cx, false);
        for (element, had_begun) in elements {
            let news = match (had_begun, element.has_begun()) {
                (false, true) => News::Begin,
                (true, false) => News::End,
                _ => continue,
            };
            let mut pending_news = self.pending_news.borrow_mut();
            pending_news.push((Dom::from_ref(&*element), news));
            if news == News::Begin && element.repetition() > 0. {
                pending_news.push((Dom::from_ref(&*element), News::SkippedRepeat));
            }
        }
    }

    /// Tells the animations that wait for it of an event.
    pub(crate) fn hear_of_event(
        &self,
        cx: &mut JSContext,
        target: &Node,
        name: &Atom,
        bubbles: bool,
    ) {
        if self.elements.borrow().is_empty() {
            return;
        }
        let is_awaited = self
            .events
            .borrow_mut()
            .get_or_insert_with(|| {
                self.elements
                    .borrow()
                    .iter()
                    .flat_map(|element| element.awaited_events())
                    .map(|(_, name)| name)
                    .collect()
            })
            .contains(&**name);
        if !is_awaited {
            return;
        }
        let path: Vec<DomRoot<Element>> = target
            .inclusive_ancestors(ShadowIncluding::No)
            .take(if bubbles { usize::MAX } else { 1 })
            .filter_map(DomRoot::downcast::<Element>)
            .collect();
        let elements: Vec<_> = self
            .elements
            .borrow()
            .iter()
            .map(|element| element.as_rooted())
            .collect();
        for element in elements {
            for (id, other_name) in element.awaited_events() {
                if other_name != **name {
                    continue;
                }
                let has_happened = match &id {
                    Some(id) => path
                        .iter()
                        .any(|element| element.get_id().is_some_and(|other| *other == **id)),
                    None => element.target(cx).is_some_and(|target| {
                        path.iter()
                            .any(|node| **node == *target.upcast::<Element>())
                    }),
                };
                if has_happened && let Some(svg) = element.drawing() {
                    element.hear_of_event(id.as_deref(), name, svg.drawing_time());
                    self.wake(&element.owner_window());
                }
            }
        }
    }

    /// Goes on to the present time. `tells` is whether scripts hear of what begins and ends.
    pub(crate) fn update(&self, cx: &mut JSContext, tells: bool) {
        if self.is_unsorted.replace(false) {
            let mut elements = self.elements.borrow_mut();
            elements.sort_by(|one, other| {
                if **one == **other {
                    std::cmp::Ordering::Equal
                } else if one
                    .upcast::<Node>()
                    .is_before(cx.no_gc(), other.upcast::<Node>())
                {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            });
        }
        // With the time of their drawings, and whether that goes on.
        let mut clocks: Vec<(DomRoot<SVGSVGElement>, f64, bool)> = Vec::new();
        let mut elements: Vec<(DomRoot<SVGAnimationElement>, f64, bool)> = Vec::new();
        for element in self.elements.borrow().iter() {
            let Some(svg) = element.drawing() else {
                continue;
            };
            let place = clocks
                .iter()
                .position(|(other, ..)| *other == svg)
                .unwrap_or_else(|| {
                    let time = svg.drawing_time();
                    let is_stopped = svg.has_stopped_clock();
                    clocks.push((svg, time, is_stopped));
                    clocks.len() - 1
                });
            let (_, time, is_stopped) = clocks[place];
            elements.push((element.as_rooted(), time, is_stopped));
        }

        let news = advance(&elements);
        self.needs_ticks.set(
            elements
                .iter()
                .any(|(element, now, is_stopped)| !is_stopped && element.needs_ticks(*now)),
        );
        self.apply(cx, &elements);

        if !tells {
            return;
        }
        let mut all_news: Vec<_> = self
            .pending_news
            .borrow_mut()
            .drain(..)
            .map(|(element, news)| (element.as_rooted(), news))
            .collect();
        all_news.extend(news);
        for (element, news) in all_news {
            let name = match news {
                News::Begin => Some("beginEvent"),
                News::End => Some("endEvent"),
                News::Repeat => Some("repeatEvent"),
                News::SkippedRepeat => None,
            };
            if let Some(name) = name {
                element
                    .upcast::<EventTarget>()
                    .fire_event(cx, Atom::from(name));
            }
            if matches!(news, News::Repeat | News::SkippedRepeat) {
                // Others can wait for a certain one.
                let name = Atom::from(format!("repeat({})", element.repetition()));
                self.hear_of_event(cx, element.upcast(), &name, false);
            }
        }
    }

    /// Tells the elements which values they have now.
    fn apply(&self, cx: &mut JSContext, elements: &[(DomRoot<SVGAnimationElement>, f64, bool)]) {
        let mut targets: Vec<(DomRoot<SVGElement>, Vec<(f64, Sample)>)> = Vec::new();
        for (element, now, _) in elements {
            let Some(target) = element.target(cx) else {
                continue;
            };
            let Some(sample) = element.sample(cx, *now, |name| target.base_value(name)) else {
                continue;
            };
            match targets.iter_mut().find(|(other, _)| *other == target) {
                Some((_, samples)) => samples.push(sample),
                None => targets.push((target, vec![sample])),
            }
        }
        let before: Vec<_> = self
            .changed
            .borrow()
            .iter()
            .map(|element| element.as_rooted())
            .collect();
        for element in before {
            if !targets.iter().any(|(target, _)| *target == element) {
                element.set_animated_values(cx.no_gc(), SVGValues::default());
            }
        }
        for (target, samples) in &mut targets {
            // What began last wins. Of the same age, what comes last in the document.
            samples.sort_by(|(one, _), (other, _)| one.total_cmp(other));
            let values = put_together(samples, |name| target.base_value(name));
            target.set_animated_values(cx.no_gc(), values);
        }
        *self.changed.borrow_mut() = targets
            .iter()
            .map(|(target, _)| Dom::from_ref(&**target))
            .collect();
    }
}

/// Lets all animations go on to their times, and those that follow others after them.
fn advance(
    elements: &[(DomRoot<SVGAnimationElement>, f64, bool)],
) -> Vec<(DomRoot<SVGAnimationElement>, News)> {
    let mut news = Vec::new();
    let mut ids: FxHashMap<String, usize> = FxHashMap::default();
    if elements
        .iter()
        .any(|(element, ..)| element.follows_others())
    {
        for (index, (element, ..)) in elements.iter().enumerate() {
            if let Some(id) = element.upcast::<Element>().get_id() {
                ids.entry(id.to_string()).or_insert(index);
            }
        }
    }
    for _ in 0..MAX_ROUNDS {
        let mut has_changed = false;
        for (element, now, _) in elements {
            let others = |id: &str, is_end: bool| match ids.get(id) {
                Some(index) => elements[*index].0.times(is_end),
                None => Vec::new(),
            };
            has_changed |=
                element.advance(*now, others, &mut |what| news.push((element.clone(), what)));
        }
        if !has_changed {
            break;
        }
    }
    news
}

fn put_together(samples: &[(f64, Sample)], base: impl Fn(&str) -> Option<String>) -> SVGValues {
    let mut values: Vec<(String, String)> = Vec::new();
    for (_, sample) in samples {
        let name = &sample.attribute;
        let place = values.iter().position(|(other, _)| other == name);
        let mut value = sample.value.clone();
        if sample.is_added {
            let below = match place {
                Some(place) => Some(values[place].1.clone()),
                None => base(name),
            };
            let is_transform = matches!(
                &**name,
                MOTION | "transform" | "gradientTransform" | "patternTransform"
            );
            if let Some(below) = below {
                if is_transform {
                    value = format!("{below} {value}");
                } else if let Some(sum) = smil::add(&below, &value) {
                    value = sum;
                }
            }
        }
        match place {
            Some(place) => values[place].1 = value,
            None => values.push((name.clone(), value)),
        }
    }
    SVGValues(values)
}
